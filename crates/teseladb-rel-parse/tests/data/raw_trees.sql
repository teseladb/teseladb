== 1bbba47e7d12e3cf
(SELECT 1,2,3 UNION SELECT 4,5,6) EXCEPT SELECT 4,5,6;
== 60fbcef69e5a84b7
(SELECT 1,2,3 UNION SELECT 4,5,6) INTERSECT SELECT 4,5,6;
== 07e11f07b4a6665a
;
== cd5526dea15e2e35
ABORT;
== d4aa3477e86552bb
ALTER COLLATION "en_US" REFRESH VERSION;
== c3728a42c7b951ae
ALTER COLLATION test0 RENAME TO test11;
== d14206066fe0da93
ALTER COLLATION test11 OWNER TO nonsense;
== 219e15e092d028ff
ALTER CONVERSION alt_conv1 RENAME TO alt_conv2;
== 4fcd6a676277767e
ALTER DATABASE regression_utf8 CONNECTION_LIMIT 123;
== 257f34c3cc738057
ALTER DEFAULT PRIVILEGES FOR ROLE regress_priv_user1 REVOKE EXECUTE ON FUNCTIONS FROM public;
== 8274f5303ce12997
ALTER DEFAULT PRIVILEGES FOR ROLE regress_priv_user1 REVOKE USAGE ON TYPES FROM public;
== 6f4ecd6e7e554775
ALTER DEFAULT PRIVILEGES GRANT ALL ON FUNCTIONS TO regress_priv_user2;
== 41ea4bddf12aa9d8
ALTER DEFAULT PRIVILEGES GRANT ALL ON LARGE OBJECTS TO regress_priv_user2;
== 63d86dbf762545de
ALTER DEFAULT PRIVILEGES GRANT ALL ON SCHEMAS TO regress_priv_user2;
== 33a6dd755a92a308
ALTER DEFAULT PRIVILEGES GRANT ALL ON SEQUENCES TO regress_priv_user2;
== ce2f339515f9a762
ALTER DEFAULT PRIVILEGES GRANT ALL ON TABLES TO regress_priv_user2;
== a99c1e3d044ac80d
ALTER DEFAULT PRIVILEGES IN SCHEMA testns GRANT EXECUTE ON ROUTINES to public;
== d095f5aecc955e85
ALTER DEFAULT PRIVILEGES IN SCHEMA testns GRANT USAGE ON TYPES to public;
== 9a054b44c2d793b9
ALTER DEFAULT PRIVILEGES IN SCHEMA testns REVOKE INSERT ON TABLES FROM regress_priv_user1;
== c86d46fc24d78a9f
ALTER DEFAULT PRIVILEGES REVOKE ALL ON SCHEMAS FROM regress_priv_user2;
== ea924637bc6a5f2f
ALTER DEFAULT PRIVILEGES REVOKE UPDATE ON LARGE OBJECTS FROM regress_priv_user2;
== 463f1cccc54cbb23
ALTER EVENT TRIGGER on_login_trigger ENABLE ALWAYS;
== 4b15710a837c6875
ALTER FOREIGN DATA WRAPPER foo NO VALIDATOR;
== a2489870c8e83114
ALTER FOREIGN DATA WRAPPER foo OPTIONS (ADD d '5');
== 9ba793986a5df241
ALTER FOREIGN DATA WRAPPER foo OPTIONS (DROP a, SET b '3', ADD c '4');
== 9f6b146bfa938759
ALTER FOREIGN DATA WRAPPER foo OPTIONS (SET c '4');
== 36804f33f971e404
ALTER FOREIGN DATA WRAPPER foo VALIDATOR bar;
== 7e6f384381b784f1
ALTER FOREIGN DATA WRAPPER test_fdw CONNECTION test_fdw_connection;
== 9792e98f7ed626b2
ALTER FOREIGN DATA WRAPPER test_fdw NO CONNECTION;
== 8d51569d476a6d1d
ALTER FOREIGN TABLE ft1 DROP COLUMN IF EXISTS no_column;
== d0dd392a1818d937
ALTER FOREIGN TABLE ft1 OPTIONS (DROP delimiter, SET quote '~', ADD escape '@');
== 9a2f4f603c97a3f5
ALTER FUNCTION functest_B_3(int) COST 100;
== 5a7566617a63793e
ALTER FUNCTION functest_C_1(int) IMMUTABLE;
== 1d44998b066259b6
ALTER FUNCTION functest_E_1(int) LEAKPROOF;
== 25ef73b4403c6585
ALTER FUNCTION functest_E_1(int) NOT LEAKPROOF;
== fd2bb7b043ca00cc
ALTER FUNCTION functest_E_2(int) STABLE;
== 506ff928f7f1fe16
ALTER FUNCTION functest_F_3(int) CALLED ON NULL INPUT;
== af876e5dd0d96396
ALTER FUNCTION my_int_eq(int, int) SUPPORT test_support_func;
== 0be3d0dd4cfde88c
ALTER FUNCTION ptest1(text) VOLATILE;
== 77b960c2385b5eee
ALTER GROUP regress_priv_user1 ADD USER regress_priv_user5;
== 7543b38b09f8dd03
ALTER INDEX ALL IN TABLESPACE regress_tblspace_renamed SET TABLESPACE pg_default;
== d4d7ced97926a47a
ALTER INDEX attmp_idx ALTER COLUMN 2 SET STATISTICS -1;
== 1d552b50e0bbb4c8
ALTER INDEX t_a_idx ATTACH PARTITION tp_pkey;
== ad2df7752d962d09
ALTER LANGUAGE alt_lang1 RENAME TO alt_lang2;
== 3c0019e71cb9ef68
ALTER LARGE OBJECT 42 OWNER TO regress_lo_user;
== ef02c2229266eec5
ALTER MATERIALIZED VIEW ALL IN TABLESPACE regress_tblspace_renamed SET TABLESPACE pg_default;
== 1a0d8109711c52c0
ALTER MATERIALIZED VIEW heapmv SET ACCESS METHOD heap2;
== a7f87a5525a686de
ALTER OPERATOR & (bit, bit) SET ("Restrict" = _int_contsel, "Join" = _int_contjoinsel);
== dd407dd69ffc63fa
ALTER OPERATOR === (boolean, boolean) SET (JOIN = NONE);
== 5bf449e5bc8060b5
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = NONE, JOIN = NONE);
== 220e991d395d503b
ALTER OPERATOR @!=(boolean, real) SET (COMMUTATOR = @=@);
== 9c091e31610f08f3
ALTER OPERATOR @+@(int4, int4) SET SCHEMA alt_nsp2;
== 634ec9ec1c08760b
ALTER OPERATOR FAMILY alt_opf13 USING hash ADD FUNCTION 1 fn_opf13(int4);
== 595e8e079dd11237
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD STORAGE invalid_storage;
== 8a30ca20b7de34d3
ALTER OPERATOR FAMILY alt_opf9 USING gist ADD OPERATOR 1 < (int4, int4) FOR ORDER BY float_ops;
== e29959d7e6e059a9
ALTER POLICY p1 ON document USING (true);
== 3880192d02c5051d
ALTER POLICY p1 ON t1 RENAME TO p1;
== 806db1134ca1d148
ALTER PROCEDURE ptest1(text) STRICT;
== 9909fb4aac6c233a
ALTER PUBLICATION pub ADD TABLE sch1.tbl1;
== 67d20ad63e6c9d40
ALTER PUBLICATION testpub5 SET ALL TABLES EXCEPT (TABLE testpub_tbl1);
== 0e1c99dda789f73a
ALTER PUBLICATION testpub5 SET TABLE testpub_rf_tbl1 WHERE (ARRAY[a] <@ ARRAY[2, 4, 6]);
== c37ba5fea2314449
ALTER PUBLICATION testpub5 SET TABLE testpub_rf_tbl1 WHERE (GREATEST(a, 10) > 10);
== db885e8e617117f0
ALTER PUBLICATION testpub5 SET TABLE testpub_rf_tbl1 WHERE (b::varchar < '2');
== 620e84a34ce9d50b
ALTER PUBLICATION testpub5 SET TABLE testpub_rf_tbl5 WHERE (a IS DOCUMENT);
== 9f31c57c46c415fd
ALTER PUBLICATION testpub5 SET TABLE testpub_rf_tbl5 WHERE (xmlexists('//foo[text() = ''bar'']' PASSING BY VALUE a));
== 6bfb9dc9ad8e975f
ALTER PUBLICATION testpub_default SET (publish = update);
== 190876defa8b6c08
ALTER PUBLICATION testpub_forall_tbls_seqs SET ALL TABLES, ALL SEQUENCES;
== 8c50a7e74a8f1a80
ALTER PUBLICATION testpub_fortable DROP TABLES IN SCHEMA pub_test;
== e965e3d4d3c1e72d
ALTER PUBLICATION testpub_fortable SET TABLES IN SCHEMA pub_test;
== 5ec81d1e636bf60c
ALTER PUBLICATION testpub_tbl9 ADD TABLES IN SCHEMA public, TABLE public.testpub_tbl7(a);
== 78313da9d8e41364
ALTER ROLE regress_passwd2 PASSWORD 'foo';
== 126ec28eb1504f57
ALTER ROUTINE ptest1(text) RENAME TO ptest1a;
== e6b9a9030789353a
ALTER RULE "_RETURN" ON rule_v1 RENAME TO abc;
== 1f3d367ccb4c9db3
ALTER SCHEMA testns OWNER TO regress_schemauser2;
== c6f2c22852368fb2
ALTER SEQUENCE itest6_a_seq OWNED BY NONE;
== 7d175dca531cfb88
ALTER SEQUENCE sequence_test10 AS smallint MINVALUE -20000;
== add08bd2d4de8800
ALTER SEQUENCE sequence_test2 RESTART WITH 24
  INCREMENT BY 4 MAXVALUE 36 MINVALUE 5 CYCLE;
== 4b13e03b72a04682
ALTER SEQUENCE sequence_test2 RESTART WITH 24
  NO CYCLE;
== 950fd2e9181bde36
ALTER SEQUENCE sequence_test2 START WITH 1;
== e0b9db2a1c90baf7
ALTER SEQUENCE serialTest1 CYCLE;
== 49428075487995a3
ALTER SEQUENCE ss1 OWNED BY deptest2.f1;
== 5f2f22a949553654
ALTER SERVER s1 VERSION '1.0' OPTIONS (servername 's1');
== ed2b6f11dfd8ea83
ALTER STATISTICS IF EXISTS ab1_a_b_stats SET STATISTICS 0;
== 3c2714ea68c2c0a1
ALTER SUBSCRIPTION regress_testsub ADD PUBLICATION testpub WITH (refresh = false);
== 8154222f9365a5da
ALTER SUBSCRIPTION regress_testsub DISABLE;
== b1c09f329062db9b
ALTER SUBSCRIPTION regress_testsub REFRESH PUBLICATION;
== d77fbc271817f29c
ALTER SUBSCRIPTION regress_testsub SET (binary = false);
== 79d11519ef68efc5
ALTER SUBSCRIPTION regress_testsub SET (streaming = parallel);
== de00e9eae59df2e6
ALTER SUBSCRIPTION regress_testsub SKIP (lsn = NONE);
== 1b688c516f4e591c
ALTER SUBSCRIPTION regress_testsub4 SET (origin = any);
== db0e2b6f3d128113
ALTER TABLE ALL IN TABLESPACE regress_tblspace_renamed SET TABLESPACE pg_default;
== 5208a1c619598065
ALTER TABLE FKTABLE ADD CONSTRAINT fk_con FOREIGN KEY(ftest1, ftest2) REFERENCES PKTABLE NOT VALID NOT ENFORCED;
== aef1bade9cbaf2b4
ALTER TABLE FKTABLE ADD CONSTRAINT fkdd FOREIGN KEY(ftest1) REFERENCES pktable
  ON DELETE CASCADE ON UPDATE NO ACTION DEFERRABLE INITIALLY DEFERRED;
== 980d80144470fbfa
ALTER TABLE FKTABLE ADD CONSTRAINT fknd FOREIGN KEY(ftest1) REFERENCES pktable
  ON DELETE CASCADE ON UPDATE NO ACTION NOT DEFERRABLE;
== c65e9dfc28bfa5e5
ALTER TABLE FKTABLE ALTER CONSTRAINT fk_con NOT ENFORCED NOT DEFERRABLE;
== 424363833d98e865
ALTER TABLE T ADD COLUMN c1 TIMESTAMP DEFAULT now();
== 84f01e0bc759def8
ALTER TABLE T ADD COLUMN c_bigint BIGINT NOT NULL DEFAULT -1;
== 3c1975848bc5fdf2
ALTER TABLE T ADD COLUMN c_interval INTERVAL DEFAULT '1 day',
              ALTER COLUMN c_time SET DEFAULT '23:59:59';
== 23d03f5c90674508
ALTER TABLE T ADD COLUMN c_num NUMERIC DEFAULT 1.00000000001,
              ALTER COLUMN c_big SET DEFAULT -9999999999999999;
== 15a3aac369d67a75
ALTER TABLE T ADD COLUMN c_small SMALLINT DEFAULT -5,
              ADD COLUMN c_small_null SMALLINT,
              ALTER COLUMN c_array
                  SET DEFAULT '{"This", "is", "no", "fantasy"}';
== 8c33f1c91730074f
ALTER TABLE T ADD COLUMN c_time TIME DEFAULT '12:00:00',
              ALTER COLUMN c_num SET DEFAULT 2.000000000000002;
== 0a598315e51e4014
ALTER TABLE a_star* ADD COLUMN a text;
== 9d22e78382849018
ALTER TABLE a_star* RENAME COLUMN a TO aa;
== 742060cf57e8255e
ALTER TABLE ab1 ALTER a SET STATISTICS 0;
== f271d1ab7bc046dd
ALTER TABLE alter_table_under_transition_tables
  ALTER COLUMN name TYPE int USING name::integer;
== 2afe9fbe0ae728b5
ALTER TABLE atnotnull1
  ADD COLUMN a INT,
  ALTER a SET NOT NULL;
== cfdffc0a18d6d9de
ALTER TABLE attdrop_test ALTER COLUMN key SET (n_distinct = 100);
== d2504d516ea4158a
ALTER TABLE attmp ADD COLUMN w interval;
== 0e14c0327a0d9dcf
ALTER TABLE attmp SET UNLOGGED;
== dfddc5f0236e448c
ALTER TABLE attmp3 add constraint attmpconstr foreign key (a) references attmp2 match full NOT VALID;
== 1e161e6661fcd5f7
ALTER TABLE attmp3 add constraint attmpconstr foreign key(a) references attmp2(b) match full;
== 34314816ecb57a68
ALTER TABLE attmp7 ADD CONSTRAINT identity CHECK (b = boo(b));
== b46df20a98d62e65
ALTER TABLE b1 ENABLE ROW LEVEL SECURITY;
== 3ef57909b68a368e
ALTER TABLE circles ADD EXCLUDE USING gist
  (c1 WITH &&, (c2::circle) WITH &&);
== e48f069069765377
ALTER TABLE clstr_tst CLUSTER ON clstr_tst_b_c;
== 78674db37c2e1834
ALTER TABLE clstr_tst SET WITHOUT CLUSTER;
== 5977ba512194ab10
ALTER TABLE cmdata2 ALTER COLUMN f1 SET COMPRESSION default;
== c5841ae089ff90a7
ALTER TABLE cmdata2 ALTER COLUMN f1 TYPE int USING f1::integer;
== 63c9fc6f115260e0
ALTER TABLE cmpart2 ALTER COLUMN f1 SET COMPRESSION lz4;
== d49354e074b3f7c6
ALTER TABLE comment ENABLE ROW LEVEL SECURITY;
== e6abecaee606054c
ALTER TABLE ctlt2 ALTER COLUMN c SET STORAGE EXTERNAL;
== 1681638dde6190d4
ALTER TABLE document ADD COLUMN dnotes text DEFAULT '';
== 6dce27fb8748b99b
ALTER TABLE document ENABLE ROW LEVEL SECURITY;
== e597dc891bab2b51
ALTER TABLE errtst_child_fastdef ADD COLUMN data int NOT NULL DEFAULT 0;
== e8c71e267f80569b
ALTER TABLE errtst_child_fastdef ADD CONSTRAINT errtest_child_fastdef_data_check CHECK (data < 10);
== 152fb9fe50016ee9
ALTER TABLE fail_part ALTER b TYPE char (2) COLLATE "POSIX";
== 3baa759647f575f6
ALTER TABLE fd_pt1 ADD COLUMN c5 integer DEFAULT 0;
== fb116f897af3fd93
ALTER TABLE fd_pt1 ALTER COLUMN c8 SET DATA TYPE text;
== 4c65b83f5384fb5f
ALTER TABLE fd_pt1 ALTER COLUMN c8 TYPE char(10) USING '0';
== 735aff0894305e17
ALTER TABLE fd_pt1 RENAME CONSTRAINT fd_pt1chk3 TO f2_check;
== cf24694dd956449b
ALTER TABLE fd_pt2_1 ADD c4 char;
== ba7f8927a67f961c
ALTER TABLE fk ADD FOREIGN KEY (a) REFERENCES pk ON UPDATE CASCADE ON DELETE CASCADE;
== f7532fcd0bacd85d
ALTER TABLE fk ADD FOREIGN KEY (a) REFERENCES pk ON UPDATE SET DEFAULT ON DELETE SET DEFAULT;
== e055a2be8ab0078c
ALTER TABLE fk_partitioned_fk ADD FOREIGN KEY (a, b)
  REFERENCES fk_notpartitioned_pk
  ON DELETE SET NULL (a);
== c54db43f3c0ba7ab
ALTER TABLE fk_partitioned_fk ADD FOREIGN KEY (a, b)
  REFERENCES fk_notpartitioned_pk MATCH SIMPLE
  ON DELETE SET NULL ON UPDATE SET NULL;
== 4e89850fc7884aab
ALTER TABLE gtest21d ADD COLUMN b INT GENERATED ALWAYS AS (a * 10) VIRTUAL NOT NULL;
== 808fdf24b827cd86
ALTER TABLE gtest29 ALTER COLUMN a DROP EXPRESSION IF EXISTS;
== 3ef0a84185fb1a42
ALTER TABLE gtest29 ALTER COLUMN a DROP EXPRESSION;
== e829826ec573db96
ALTER TABLE gtestnn_parent ALTER COLUMN f3 SET EXPRESSION AS (nullif(f1, 2) + nullif(f2, 11));
== f89e8cd058dccd5d
ALTER TABLE has_volatile ADD col3 timestamptz DEFAULT current_timestamp;
== 95b7cbe3ffa72261
ALTER TABLE has_volatile ADD col7 int GENERATED ALWAYS AS (55) stored;
== dfabf6cb6280ec7a
ALTER TABLE hash_parted2 DETACH PARTITION part_hp CONCURRENTLY;
== 4b47d8fb92fe0aab
ALTER TABLE heaptable SET ACCESS METHOD DEFAULT;
== 2500ca5646bfaa21
ALTER TABLE inhta ADD COLUMN i int, ADD COLUMN j bigint DEFAULT 1;
== e32681ff037d369d
ALTER TABLE itest18 SET LOGGED;
== f317c8c2dc00ff2f
ALTER TABLE itest18 SET UNLOGGED, ALTER COLUMN a ADD GENERATED ALWAYS AS IDENTITY;
== 071d02494d32af10
ALTER TABLE itest4 ALTER COLUMN a DROP IDENTITY IF EXISTS;
== d2f74a58cd51e233
ALTER TABLE itest6 ALTER COLUMN a SET GENERATED BY DEFAULT SET INCREMENT BY 2 SET START WITH 100 RESTART;
== ccbbf142752ec132
ALTER TABLE itest8
  ADD COLUMN f3 int NOT NULL,
  ALTER COLUMN f3 ADD GENERATED ALWAYS AS IDENTITY,
  ALTER COLUMN f3 SET GENERATED BY DEFAULT SET INCREMENT 10;
== 9299b51a30075b8b
ALTER TABLE lt1 ADD PRIMARY KEY (a);
== 85ff95f60e0461c3
ALTER TABLE m ADD UNIQUE (k);
== 3d0c4e5f060c1aa0
ALTER TABLE no_index_cleanup SET (vacuum_index_cleanup = off,
    toast.vacuum_index_cleanup = yes);
== cd54cf1b8eadf85f
ALTER TABLE notnull_tbl1 ADD CONSTRAINT nn1 NOT NULL a NOT VALID NO INHERIT;
== e436a5336925cc58
ALTER TABLE notnull_tbl1 ADD NOT NULL a NOT VALID,
	ADD NOT NULL b NOT VALID;
== 410423ca99fcbaf1
ALTER TABLE persons ADD COLUMN comment text;
== 13e6024a27a4365c
ALTER TABLE persons ALTER COLUMN name TYPE varchar;
== 4231b2f5a5485775
ALTER TABLE pk5 DROP COLUMN b, DROP COLUMN c;
== e86c0746eb459e92
ALTER TABLE pp_nn_1 VALIDATE CONSTRAINT nn1;
== c71d5aca35c243bc
ALTER TABLE r1 ADD c int GENERATED ALWAYS AS (a * 100) VIRTUAL;
== 48ba4cfdd01bbdb7
ALTER TABLE r1 FORCE ROW LEVEL SECURITY;
== be36f65d2ad0ba48
ALTER TABLE r1 NO FORCE ROW LEVEL SECURITY;
== 5aa8a9eb43e50e2e
ALTER TABLE r2 DISABLE ROW LEVEL SECURITY;
== 9f5dfd1f7e75b6a3
ALTER TABLE ref ADD FOREIGN KEY(f1,f2) REFERENCES pt;
== df34bf30da47bf9d
ALTER TABLE ref ALTER CONSTRAINT ref_f1_f2_fkey
  DEFERRABLE INITIALLY DEFERRED;
== 44a5875dad8a3611
ALTER TABLE regular_table DETACH PARTITION any_name FINALIZE;
== f50971a7a01fd2b9
ALTER TABLE rf_tbl_abcd_pk REPLICA IDENTITY NOTHING;
== 9fb712e1b4b9060b
ALTER TABLE ruletest1 DISABLE RULE rule1;
== d5481257893a2103
ALTER TABLE ruletest1 ENABLE REPLICA RULE rule1;
== ddd374a450ecb360
ALTER TABLE ruletest1 ENABLE RULE rule1;
== 10da3dea63c7a7b7
ALTER TABLE source OWNER TO regress_merge_privs;
== 7ed565811ded4eae
ALTER TABLE sts_sch1.tbl ALTER COLUMN a TYPE SMALLINT;
== bc28e4e3c293a356
ALTER TABLE t ADD COLUMN b int NOT NULL DEFAULT 7 CHECK (b > 0);
== 7f2ee04b829b21e5
ALTER TABLE t2 ADD COLUMN c domain3 default left(random()::text,3);
== 65683a945105e9c8
ALTER TABLE target ADD PRIMARY KEY (tid);
== 2c5b373d9dffc2eb
ALTER TABLE target OWNER TO regress_merge_privs;
== 87b572450070857d
ALTER TABLE temporal_fk_rng2rng
  ADD CONSTRAINT temporal_fk_rng2rng_fk
  FOREIGN KEY (parent_id, PERIOD valid_at)
  REFERENCES temporal_rng
  ON UPDATE NO ACTION;
== e93bdffd4205ae37
ALTER TABLE temporal_rng3 ADD CONSTRAINT temporal_rng3_uq UNIQUE (id, valid_at WITHOUT OVERLAPS);
== ffba58e771c52d47
ALTER TABLE test_add_column
	ADD IF NOT EXISTS c6 integer;
== 3864a006e5ff9dd8
ALTER TABLE test_add_column
	DROP IF EXISTS c6;
== 46c584ffe458e00f
ALTER TABLE test_replica_identity REPLICA IDENTITY DEFAULT;
== b4695d383cc17ddc
ALTER TABLE testpub_tbl6 REPLICA IDENTITY FULL;
== 08d59305655f2ea5
ALTER TABLE trgfire ENABLE TRIGGER tg;
== d772233300ef147b
ALTER TABLE tt7 NOT OF;
== aa32d801f4d56533
ALTER TABLE vtype
      ALTER b TYPE text USING b::text,
      ALTER c TYPE text USING c::text;
== 43a32e09cc011669
ALTER TABLE vtype ADD COLUMN b DOUBLE PRECISION DEFAULT 0.2;
== 7a58238bd3a37110
ALTER TABLE vtype ADD COLUMN c BOOLEAN DEFAULT true;
== 03d1d898b67a8733
ALTER TABLESPACE regress_tblspace RESET (random_page_cost = 2.0);
== f3f1053252510301
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  ADD MAPPING FOR word, word WITH ispell;
== 643e602a3f0c94f5
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  ALTER MAPPING FOR word, word WITH ispell;
== a7182a6c3f0d30a4
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING FOR word;
== 15c1baa431349357
ALTER TEXT SEARCH CONFIGURATION hunspell_tst ALTER MAPPING
	REPLACE ispell WITH hunspell;
== 4206144e9ece1970
ALTER TYPE atcomp ALTER ATTRIBUTE a TYPE bigint CASCADE;
== d989f46ce27d3aa2
ALTER TYPE bogus RENAME VALUE 'good' to 'bad';
== 34d27992694a763f
ALTER TYPE myvarchar SET (
    send = myvarcharsend,
    receive = myvarcharrecv,
    typmod_in = varchartypmodin,
    typmod_out = varchartypmodout,
    -- these are bogus, but it's safe as long as we don't use the type:
    analyze = ts_typanalyze,
    subscript = raw_array_subscript_handler
);
== ab2ccb788fbc7828
ALTER TYPE myvarchar SET (storage = plain);
== 0476501872381fe1
ALTER TYPE planets ADD VALUE 'pluto' AFTER 'zeus';
== 695a34e90c6af953
ALTER TYPE planets ADD VALUE IF NOT EXISTS 'pluto';
== 018e2ed71f27a5dc
ALTER TYPE test_type DROP ATTRIBUTE IF EXISTS c;
== 25451b8eff0821c0
ALTER TYPE test_type RENAME ATTRIBUTE a TO aa;
== c33f5bb3d965b90e
ALTER TYPE test_type2 ADD ATTRIBUTE c text CASCADE;
== e67faaaa770dc214
ALTER TYPE test_type2 ALTER ATTRIBUTE b TYPE varchar CASCADE;
== 53dcb36c60c25be8
ALTER USER MAPPING FOR current_user SERVER s8 OPTIONS (DROP user, SET password 'public');
== 3d77eebe64c44a74
ALTER VIEW rw_view1 SET (check_option=local);
== 0f14040ffca55667
ALTER VIEW rw_view2 SET (check_option=cascaded);
== 533eaa3708c1352e
ANALYZE (SKIP_LOCKED, VERBOSE) does_not_exist;
== 51b75c9d186e4171
ANALYZE ONLY only_parted;
== 971b6874a571d9dd
ANALYZE target;
== 3dede02342b63fdf
ANALYZE;
== f540c23754172e21
BEGIN ISOLATION LEVEL SERIALIZABLE;
== 86a12bd8979c38b8
BEGIN TRANSACTION DEFERRABLE;
== 90977602a2d418ff
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
== e9d16dbd0d47703f
BEGIN TRANSACTION;
== 16684459cf2eae32
BEGIN;
== a5999a6d8c46526a
CALL ptest1(substring(random()::numeric(20,15)::text, 1, 1));
== 7b45bca9970b2ec6
CALL ptest10(a => null, b => 8, c => 2);
== 5d449e4361f74f59
CALL ptest7(least('a', 'b'), 'a');
== 6ce4da0dd7ff5846
CALL ptest9(1./0.);
== 224ca2f71375fa02
CALL version();
== f164fff83e767cc3
CHECKPOINT (MODE WRONG);
== 2e445b24b9c85da8
CHECKPOINT;
== 995f199302b40848
CLOSE ALL;
== e457bb0e8876a273
CLOSE c;
== 1d930072f433b2d9
CLUSTER t USING t_pkey;
== bbdc2acf81c30b64
COMMENT ON AGGREGATE newavg (int4) IS NULL;
== b51ccae92826548a
COMMENT ON COLLATION test0 IS 'US English';
== 4c0bbdd352b062d6
COMMENT ON COLUMN ctlt1.a IS 'A';
== a77e9772ca2eafe0
COMMENT ON CONVERSION myconv IS NULL;
== 3e9ffaba313b820f
COMMENT ON INDEX six IS '';
== 01318bc3780dd6c7
COMMENT ON OPERATOR ###### (int4, int8) IS 'bad infix';
== 58690584cf79c904
COMMENT ON PUBLICATION testpub_default IS 'test publication';
== 7dee4958a75b1f30
COMMENT ON ROLE regress_hasprivs IS '';
== 2b57931fdb39a59e
COMMENT ON RULE rtest_v1_del ON rtest_v1 IS NULL;
== 168e7ee0593da747
COMMENT ON SEQUENCE asdf IS 'won''t work';
== 2c30238a73525b9b
COMMENT ON SERVER s1 IS 'foreign server';
== 2e7737cf24756556
COMMENT ON STATISTICS ctlt1_a_b_stat IS 'ab stats';
== c662ef1d034d7cd7
COMMENT ON SUBSCRIPTION regress_testsub IS 'test subscription';
== aba9538f0a891f21
COMMENT ON TRIGGER no_such_trigger ON main_table IS 'wrong';
== f490e25c41648249
COMMENT ON VIEW toyemp IS NULL;
== f6f0f93f45b83941
COMMIT AND CHAIN;
== 91e7248a63e0db02
COMMIT PREPARED 'test';
== 9a87e948b6346124
COMMIT TRANSACTION;
== 81e3bef50b24fb7d
COMMIT;
== c55b84b61dbae066
COPY (
  MERGE INTO target USING source ON (true)
  WHEN MATCHED THEN DELETE
) TO stdout;
== 14c49ec54de98c92
COPY (SELECT * FROM copy_t ORDER BY a ASC) TO STDOUT WITH DELIMITER ',';
== 6680f8ae6d34f3ac
COPY bool_test FROM STDIN NULL 'null';
== a0b644b0639ea1a7
COPY pp TO stdout(header);
== f9c9f6cc99ef11bc
COPY t1 FROM stdin WITH ;
== 00d75307f6212ef8
COPY testnull TO stdout WITH NULL AS E'\\0';
== 95fdbd67a2c14438
COPY vistest FROM stdin CSV FREEZE;
== d822358749d12d54
COPY x from stdin (delimiter ',', delimiter ',');
== eb5e629082216b76
COPY x from stdin (encoding 'sql_ascii', encoding 'sql_ascii');
== bd9a6b545cb2c5a9
COPY x from stdin (escape ':', escape ':');
== 6258c6a29e7b5eb2
COPY x from stdin (format BINARY, null 'x');
== 84516f8cb0413ff1
COPY x from stdin (format CSV, FORMAT CSV);
== 9c4eb85d199778be
COPY x from stdin (format TEXT, force_null *);
== e59a4fa35c44fafe
COPY x from stdin (freeze off, freeze on);
== ebbc3df070d2658a
COPY x from stdin (header off, header on);
== 9a4bdcf313a1a2ce
COPY x from stdin (log_verbosity default, log_verbosity verbose);
== 54c47c57e022f193
COPY x from stdin (on_error ignore, on_error ignore);
== 1bf5c07766a25b82
COPY x from stdin (quote ':', quote ':');
== f6bdaf0f320d18a2
COPY x from stdin WHERE a = 50004;
== c5b80e9059b8c51d
COPY x from stdin WITH DELIMITER AS ':' NULL AS E'\\X' ENCODING 'sql_ascii';
== 1d9191cb75b0f8ad
COPY x from stdin with (header -1);
== d8d6fa6a39dbae27
COPY x from stdin;
== 1c32e80c86ede4d9
COPY x to stdout with (header '2');
== fcecc240fae9e157
COPY x to stdout with (header 2);
== 43769f0c61e54bee
COPY y TO stdout (FORMAT CSV);
== 788d8fa05641d0fe
COPY y TO stdout WITH CSV FORCE QUOTE *;
== 155ca03286f04937
COPY y TO stdout WITH CSV QUOTE '''' DELIMITER '|';
== c6da54ad15f99349
COPY y TO stdout WITH CSV;
== 855ad42a4257c2d7
CREATE ACCESS METHOD bogus TYPE INDEX HANDLER int4in;
== 4f7789de52186dfb
CREATE ACCESS METHOD bogus TYPE TABLE HANDLER int4in;
== f1b0ea6ba4c0a57e
CREATE AGGREGATE mysum (int)
(
	stype = int,
	sfunc = int4pl,
	parallel = pear
);
== e471075e629a5060
CREATE AGGREGATE newcnt ("any") (
   sfunc = int8inc_any, stype = int8,
   support = int8inc_support,
   initcond = '0'
);
== f9545d42e999e876
CREATE AGGREGATE schema_two.newton
  (BASETYPE = int, SFUNC = schema_two.add, STYPE = int);
== 3c833b867a93de38
CREATE CAST (int4 AS casttesttype) WITH INOUT;
== a6bdac067ec85b18
CREATE CAST (ri_ioint AS int4) WITH INOUT AS IMPLICIT;
== fb62914d500910fc
CREATE CAST (text AS casttesttype) WITHOUT FUNCTION AS IMPLICIT;
== b446d10194c27fea
CREATE COLLATION coll_dup_chk (FROM = "C", VERSION = "1");
== 92b4e9f9a106a953
CREATE COLLATION coll_dup_chk (VERSION = '1', VERSION = "NONSENSE", LOCALE = '');
== cf0c49ff7fefdc6b
CREATE CONSTRAINT TRIGGER t AFTER INSERT ON sro_trojan_table
    INITIALLY DEFERRED FOR EACH ROW EXECUTE PROCEDURE sro_trojan();
== e83a6de12fb475c2
CREATE CONVERSION myconv FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
== 54a7a52afc520d71
CREATE DATABASE regression_tbd
	ENCODING utf8 LC_COLLATE "C" LC_CTYPE "C" TEMPLATE template0;
== bb0d0931b6b8d44a
CREATE DEFAULT CONVERSION public.mydef FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
== bab3fbf85e53255e
CREATE DOMAIN atdomain AS atcomp DEFAULT ROW(333)::atcomp;
== 0a1ac374fe717428
CREATE DOMAIN gtestdomainnn AS int CHECK (VALUE IS NOT NULL);
== a5c9a1c9c176b889
CREATE DOMAIN int4_d as integer check (value <> 10);
== 4ea4e937771a87fe
CREATE DOMAIN jd1 AS json CHECK ((VALUE ->'a')::text <> '3');
== 1f43f9509d9628a6
CREATE DOMAIN jd3 AS text CHECK (VALUE <> 'a');
== 0a2bef796abb175b
CREATE DOMAIN queryfuncs_int AS int CHECK (1 / coalesce(VALUE, 0) = 0);
== 4676d8a66145096e
CREATE DOMAIN rgb AS rainbow CHECK (VALUE IN ('red', 'green', 'blue'));
== b8afdb06167f73b4
CREATE DOMAIN rta_dom AS boolean CHECK (rta_func());
== c2059f7b621fd333
CREATE DOMAIN sqljson_char2 AS char(2) CHECK (VALUE NOT IN ('12'));
== ae8afcc5549ac815
CREATE DOMAIN testdomain_i AS int COLLATE "POSIX";
== 37934616d2a6f58c
CREATE EVENT TRIGGER undroppable ON sql_drop
	EXECUTE PROCEDURE undroppable();
== f2f1e3e2466b7b6d
CREATE FOREIGN TABLE ctl_foreign_table1(LIKE ctl_table EXCLUDING ALL) SERVER ctl_s0;
== bb27708e7a32f63c
CREATE FOREIGN TABLE fp PARTITION OF tableam_parted_a_heap2 DEFAULT SERVER x;
== 738d0eb067d8d3ce
CREATE FOREIGN TABLE ft1 (
	c1 integer OPTIONS ("param 1" 'val1') PRIMARY KEY,
	c2 text OPTIONS (param2 'val2', param3 'val3'),
	c3 date
) SERVER s0 OPTIONS (delimiter ',', quote '"', "be quoted" 'value');
== cc92c48ad4bd7fdf
CREATE FUNCTION atfunc(int) RETURNS atcomp IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN ROW($1); END$$;
== 0b82fb8aef520e7d
CREATE FUNCTION city_delete() RETURNS trigger LANGUAGE plpgsql AS $$
begin
    DELETE FROM city_table WHERE city_id = OLD.city_id;
    if NOT FOUND then RETURN NULL; end if;
    RETURN OLD;
end;
$$;
== 1d643bcce5ac73b2
CREATE FUNCTION city_insert() RETURNS trigger LANGUAGE plpgsql AS $$
declare
    ctry_id int;
begin
    if NEW.country_name IS NOT NULL then
        SELECT country_id, continent INTO ctry_id, NEW.continent
            FROM country_table WHERE country_name = NEW.country_name;
        if NOT FOUND then
            raise exception 'No such country: "%"', NEW.country_name;
        end if;
    else
        NEW.continent := NULL;
    end if;

    if NEW.city_id IS NOT NULL then
        INSERT INTO city_table
            VALUES(NEW.city_id, NEW.city_name, NEW.population, ctry_id);
    else
        INSERT INTO city_table(city_name, population, country_id)
            VALUES(NEW.city_name, NEW.population, ctry_id)
            RETURNING city_id INTO NEW.city_id;
    end if;

    RETURN NEW;
end;
$$;
== bf38ecfc1ae343d0
CREATE FUNCTION city_update() RETURNS trigger LANGUAGE plpgsql AS $$
declare
    ctry_id int;
begin
    if NEW.country_name IS DISTINCT FROM OLD.country_name then
        SELECT country_id, continent INTO ctry_id, NEW.continent
            FROM country_table WHERE country_name = NEW.country_name;
        if NOT FOUND then
            raise exception 'No such country: "%"', NEW.country_name;
        end if;

        UPDATE city_table SET city_name = NEW.city_name,
                              population = NEW.population,
                              country_id = ctry_id
            WHERE city_id = OLD.city_id;
    else
        UPDATE city_table SET city_name = NEW.city_name,
                              population = NEW.population
            WHERE city_id = OLD.city_id;
        NEW.continent := OLD.continent;
    end if;

    if NOT FOUND then RETURN NULL; end if;
    RETURN NEW;
end;
$$;
== f5d4a2f4c26f4aa6
CREATE FUNCTION cl_run(stmt text, late bool) RETURNS int
LANGUAGE plpgsql VOLATILE AS
$$ BEGIN
  IF NOT late OR
      EXISTS (SELECT 1 FROM pg_cursors WHERE name IN ('c', '')) THEN
    EXECUTE stmt;
  END IF;
  RETURN 1;
END $$;
== 06436139ae9d613e
CREATE FUNCTION compositetable_grow() RETURNS int VOLATILE LANGUAGE plpgsql AS $$
BEGIN
  FOR i IN 1..100 LOOP
    EXECUTE format('ALTER TABLE compositetable_type ADD COLUMN y%s text', i);
  END LOOP;
  RETURN 7;
END $$;
== 92f729cd1a45e3a0
CREATE FUNCTION customcontsel(internal, oid, internal, integer)
RETURNS float8 AS 'contsel' LANGUAGE internal STABLE STRICT;
== b1f6da10d2bd1017
CREATE FUNCTION dogrant_ok() RETURNS void LANGUAGE sql SECURITY DEFINER AS
	'GRANT regress_priv_group2 TO regress_priv_user5';
== 01bbf74a4174b570
CREATE FUNCTION eatarray(x real[]) RETURNS real[]
LANGUAGE plpgsql STRICT IMMUTABLE AS $$
BEGIN
    x[1] := x[1] + 1;
    RETURN x;
END;
$$;
== a2ff8c4d7a3c42e7
CREATE FUNCTION f_leak (text)
       RETURNS bool LANGUAGE 'plpgsql' COST 0.0000001
       AS 'BEGIN RAISE NOTICE ''f_leak => %'', $1; RETURN true; END';
== 1ee3040a1451d144
CREATE FUNCTION fk_err_vcast(fk_err_vch) RETURNS int LANGUAGE plpgsql AS $$
BEGIN
    IF $1.v = 97 THEN
        RAISE EXCEPTION 'fk_err_vcast: %', $1.v;
    END IF;
    IF $1.v = 1 THEN
        IF current_setting('fk_err.flip', true) = 'on' THEN
            GRANT SELECT ON fk_err_pk TO regress_fk_err_role;
            PERFORM set_config('fk_err.flip', 'off', true);
        ELSE
            REVOKE SELECT ON fk_err_pk FROM regress_fk_err_role;
            PERFORM set_config('fk_err.flip', 'on', true);
        END IF;
        BEGIN
            INSERT INTO fk_err_fk VALUES (row(97)::fk_err_vch);
        EXCEPTION WHEN raise_exception THEN NULL;
        END;
    END IF;
    RETURN $1.v;
END$$;
== b0298721d366c270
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
== 71b06c428006cba4
CREATE FUNCTION float8mi_n(float8, float8) RETURNS float8 AS
$$ SELECT $1 - $2; $$
LANGUAGE SQL;
== cc0f1bc2d698b688
CREATE FUNCTION fn_opf14 (int4) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
== dfa2e328f9df39d2
CREATE FUNCTION foo_from_bar(colname TEXT, tablename TEXT, filter TEXT)
RETURNS SETOF TEXT
LANGUAGE plpgsql
AS $function$
DECLARE
  sql TEXT;
BEGIN
  sql := format('SELECT %I::text FROM %I', colname, tablename);
  IF filter IS NOT NULL THEN
    sql := CONCAT(sql, format(' WHERE %I::text = $1', colname));
  END IF;
  RETURN QUERY EXECUTE sql USING filter;
END;
$function$ STABLE;
== c1c0f560e05156e8
CREATE FUNCTION fp_cid_eq(int, int) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
    UPDATE fp_pk_cid SET v = v + 1 WHERE id OPERATOR(pg_catalog.=) $1;
    RETURN $1 OPERATOR(pg_catalog.=) $2;
END$$;
== d552d645999661ed
CREATE FUNCTION func() RETURNS VOID AS
$$ ALTER SUBSCRIPTION regress_testsub SET PUBLICATION mypub WITH (refresh = true) $$ LANGUAGE SQL;
== 80c37f708094750e
CREATE FUNCTION func_with_set_params() RETURNS integer
    AS 'select 1;'
    LANGUAGE SQL
    SET search_path TO PG_CATALOG
    SET extra_float_digits TO 2
    SET work_mem TO '4MB'
    SET datestyle to iso, mdy
    SET temp_tablespaces to NULL
    SET local_preload_libraries TO "Mixed/Case", 'c:/''a"/path', '', '0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789'
    IMMUTABLE STRICT;
== 69d64968e26e9c8f
CREATE FUNCTION functest_B_4(int) RETURNS bool LANGUAGE 'sql'
       VOLATILE AS 'SELECT $1 < 0';
== ea0cdaf94bf0372f
CREATE FUNCTION functest_C_2(int) RETURNS bool LANGUAGE 'sql'
       SECURITY DEFINER AS 'SELECT $1 = 0';
== 3573f7c77926c194
CREATE FUNCTION functest_C_3(int) RETURNS bool LANGUAGE 'sql'
       SECURITY INVOKER AS 'SELECT $1 < 0';
== eb2436c4aed452e3
CREATE FUNCTION functest_E_2(int) RETURNS bool LANGUAGE 'sql'
       LEAKPROOF AS 'SELECT $1 > 100';
== 8fc58e8982baadad
CREATE FUNCTION functest_F_2(int) RETURNS bool LANGUAGE 'sql'
       CALLED ON NULL INPUT AS 'SELECT $1 = 50';
== 28f8cda4bc641685
CREATE FUNCTION functest_F_3(int) RETURNS bool LANGUAGE 'sql'
       RETURNS NULL ON NULL INPUT AS 'SELECT $1 < 50';
== 9dc26a9f70a893b6
CREATE FUNCTION functest_F_4(int) RETURNS bool LANGUAGE 'sql'
       STRICT AS 'SELECT $1 = 50';
== 7e5bc71375f053a0
CREATE FUNCTION functest_S_14() RETURNS bigint
    RETURN (SELECT count(*) FROM functestv3);
== cee7d773f894312b
CREATE FUNCTION functest_S_2(a text[]) RETURNS int
    RETURN a[1]::int;
== 58db91f2c09d1e69
CREATE FUNCTION functest_S_3() RETURNS boolean
    RETURN false;
== 33fdfe75cc589204
CREATE FUNCTION functest_S_xx(x date) RETURNS boolean
    LANGUAGE SQL
    RETURN x > 1;
== 26c2d0133202388e
CREATE FUNCTION functest_S_xxx(x int) RETURNS int
    LANGUAGE SQL
    AS $$ SELECT x * 2 $$
    RETURN x * 3;
== c907eefef768ce09
CREATE FUNCTION gf1(a int) RETURNS int AS $$ SELECT a * 3 $$ IMMUTABLE LANGUAGE SQL;
== 6e136ade08ded523
CREATE FUNCTION hobbies_by_name(hobbies_r.name%TYPE)
   RETURNS hobbies_r.person%TYPE
   AS 'select person from hobbies_r where name = $1'
   LANGUAGE SQL;
== 52d022c3becf8a7a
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
== 874415b8748d81ba
CREATE FUNCTION lookup_eq(a int, b int) RETURNS bool
LANGUAGE plpgsql STABLE AS $$
BEGIN
    RETURN a = b AND EXISTS (SELECT 1 FROM lookup_rows AS r WHERE r.v = a);
END;
$$;
== b49ec9ccc6ada2f2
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
== 2b4647e194f6eb43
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
== 8fb32a794e857e9a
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
== 3d6b89987e032249
CREATE FUNCTION mood_to_json(mood) RETURNS json AS $$
  SELECT to_json($1::text);
$$ LANGUAGE sql IMMUTABLE;
== cdcdef336d08f5d4
CREATE FUNCTION mvtest_func()
  RETURNS void AS $$
BEGIN
  CREATE MATERIALIZED VIEW mvtest1 AS SELECT 1 AS x;
  CREATE MATERIALIZED VIEW mvtest2 AS SELECT 1 AS x WITH NO DATA;
END;
$$ LANGUAGE plpgsql;
== 2984baa623e540ea
CREATE FUNCTION my_cmp (int4, int4)
RETURNS int LANGUAGE sql AS
$$
	SELECT
		CASE WHEN $1 < $2 THEN -1
				WHEN $1 > $2 THEN  1
				ELSE 0
		END;
$$;
== 62e2fffa60bea182
CREATE FUNCTION my_gen_series(int, int) RETURNS SETOF integer
  LANGUAGE internal STRICT IMMUTABLE PARALLEL SAFE
  AS $$generate_series_int4$$
  SUPPORT test_support_func;
== ce68f7dff5c089f3
CREATE FUNCTION my_int4_sort(int4,int4) RETURNS int LANGUAGE sql
  AS $$ SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 > $2 THEN 1 ELSE -1 END; $$;
== 145172b6aeadbb7e
CREATE FUNCTION mytrigger() RETURNS trigger LANGUAGE plpgsql as $$
begin
	if row(old.*) = row(new.*) then
		raise notice 'row % not changed', new.f1;
	else
		raise notice 'row % changed', new.f1;
	end if;
	return new;
end$$;
== 2bcb80fcfbb22e8a
CREATE FUNCTION myvarcharsend(myvarchar) RETURNS bytea
LANGUAGE internal STABLE PARALLEL SAFE STRICT AS 'varcharsend';
== 3a5d9609c37e8226
CREATE FUNCTION nth_value_def(val anyelement, n integer = 1) RETURNS anyelement
  LANGUAGE internal WINDOW IMMUTABLE STRICT AS 'window_nth_value';
== 589efecfc98f0b07
CREATE FUNCTION on_login_proc() RETURNS event_trigger AS $$
BEGIN
  INSERT INTO user_logins (who) VALUES (SESSION_USER);
  RAISE NOTICE 'You are welcome!';
END;
$$ LANGUAGE plpgsql;
== f81b835d43c331fe
CREATE FUNCTION part_hashint4_error(value int4, seed int8) RETURNS int8
LANGUAGE SQL STRICT IMMUTABLE PARALLEL SAFE AS
$$ SELECT value + seed + random()::int/0 $$;
== 617257b7ee07f537
CREATE FUNCTION public.sql_func_with_transform(int) RETURNS int LANGUAGE sql
AS 'select $1 + 1'
TRANSFORM FOR TYPE int;
== e68ed4b37cf16ef7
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
== ee434ca3361ae856
CREATE FUNCTION rta_func() RETURNS SETOF rta_type LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT ROW(1, '\x4649584d45'::bytea)::rta_type;
END;
$$;
== 4c8d43212fad8b64
CREATE FUNCTION rta_func(n int) RETURNS json LANGUAGE plpgsql AS $$
BEGIN
  IF n = 2 THEN
    ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  END IF;
  RETURN '{"b": "\\x4649584d45"}'::json;
END;
$$;
== 4b39d2917e1febb4
CREATE FUNCTION snoop(anyelement)
RETURNS boolean AS
$$
BEGIN
  RAISE NOTICE 'snooped value: %', $1;
  RETURN true;
END;
$$
LANGUAGE plpgsql COST 0.000001;
== bb51c84e68d4a0b1
CREATE FUNCTION sro_ifun(int) RETURNS int AS $$
BEGIN
	-- Below we set the table's owner to regress_sro_user
	ASSERT current_user = 'regress_sro_user',
		format('sro_ifun(%s) called by %s', $1, current_user);
	RETURN $1;
END;
$$ LANGUAGE plpgsql IMMUTABLE;
== 7bd4f977db4348ed
CREATE FUNCTION stats_import.drop_during_import_ext(uuid) RETURNS boolean
  LANGUAGE plpgsql AS $$
BEGIN
  DROP STATISTICS stats_import.test_reentrant_stat2;
  RETURN true;
END;
$$;
== 0a66548f196edb8d
CREATE FUNCTION test_encoding(encoding text, description text, input bytea)
RETURNS VOID LANGUAGE plpgsql AS
$$
DECLARE
	prefix text;
	len int;
	wchars int[];
	round_trip bytea;
	result text;
BEGIN
	prefix := rpad(encoding || ' ' || description || ':', 28);

	-- XXX could also test validation, length functions and include client
	-- only encodings with these test cases

	IF test_valid_server_encoding(encoding) THEN
		wchars := test_text_to_wchars(encoding, test_bytea_to_text(input));
		round_trip = test_text_to_bytea(test_wchars_to_text(encoding, wchars));
		if input = round_trip then
			result := 'OK';
		elsif length(input) > length(round_trip) and round_trip = substr(input, 1, length(round_trip)) then
			result := 'truncated';
		else
			result := 'failed';
		end if;
		RAISE NOTICE '% % -> % -> % = %', prefix, input, wchars, round_trip, result;
	END IF;
END;
$$;
== d46da6ca700084a9
CREATE FUNCTION test_memoize_bytehash(text) RETURNS int
  AS $$ SELECT hashtext($1 COLLATE "C") $$
  LANGUAGE sql IMMUTABLE STRICT;
== eef8fda11f78a610
CREATE FUNCTION test_temp_pin(p_start int, p_end int)
RETURNS void
LANGUAGE plpgsql
AS $f$
  DECLARE
      cursorname text;
      query text;
  BEGIN
    FOR i IN p_start..p_end LOOP
       cursorname = 'c_'||i;
       query = format($q$DECLARE %I CURSOR FOR SELECT ctid FROM test_temp WHERE ctid >= '( %s, 1)'::tid $q$, cursorname, i);
       EXECUTE query;
       EXECUTE 'FETCH NEXT FROM '||cursorname;
       -- for test development
       -- RAISE NOTICE '%: %', cursorname, query;
    END LOOP;
  END;
$f$;
== 370a96229e6ab43d
CREATE FUNCTION testpub_rf_func2() RETURNS integer IMMUTABLE AS $$ BEGIN RETURN 123; END; $$ LANGUAGE plpgsql;
== 785e3eea7084ae9f
CREATE FUNCTION transition_table_base_ins_func()
  RETURNS trigger
  LANGUAGE plpgsql
AS $$
DECLARE
  t text;
  l text;
BEGIN
  t = '';
  FOR l IN EXECUTE
           $q$
             EXPLAIN (TIMING off, COSTS off, VERBOSE on)
             SELECT * FROM newtable
           $q$ LOOP
    t = t || l || E'\n';
  END LOOP;

  RAISE INFO '%', t;
  RETURN new;
END;
$$;
== 652d999f3708c060
CREATE FUNCTION transition_table_level1_ri_parent_upd_func()
  RETURNS TRIGGER
  LANGUAGE plpgsql
AS $$
  DECLARE
    x int;
  BEGIN
    WITH p AS (SELECT level1_no, sum(delta) cnt
                 FROM (SELECT level1_no, 1 AS delta FROM i
                       UNION ALL
                       SELECT level1_no, -1 AS delta FROM d) w
                 GROUP BY level1_no
                 HAVING sum(delta) < 0)
    SELECT level1_no
      FROM p JOIN transition_table_level2 c ON c.parent_no = p.level1_no
      INTO x;
    IF FOUND THEN
      RAISE EXCEPTION 'RI error';
    END IF;
    RETURN NULL;
  END;
$$;
== 58c58c64351c4d92
CREATE FUNCTION truncate_in_subxact() RETURNS VOID AS
$$
BEGIN
	TRUNCATE vistest;
EXCEPTION
  WHEN OTHERS THEN
	INSERT INTO vistest VALUES ('subxact failure');
END;
$$ language plpgsql;
== a7fc43e232874f00
CREATE FUNCTION unbounded(x int) RETURNS int LANGUAGE SQL IMMUTABLE RETURN x;
== 33edfdca208e05de
CREATE FUNCTION unbounded_syntax_test1b(x int) RETURNS TABLE (a int, b int, c int)
LANGUAGE SQL
AS $$
  SELECT sum(unique1) over (rows between x preceding and x following),
         unique1, four
  FROM tenk1 WHERE unique1 < 10;
$$;
== 3d0c60023958700f
CREATE FUNCTION unbounded_syntax_test2b(unbounded int) RETURNS TABLE (a int, b int, c int)
LANGUAGE SQL
AS $$
  SELECT sum(unique1) over (rows between unbounded preceding and unbounded following),
         unique1, four
  FROM tenk1 WHERE unique1 < 10;
$$;
== 3004ef0bb4351ed4
CREATE FUNCTION update_using_indirect()
        RETURNS trigger
        LANGUAGE plpgsql AS $$
BEGIN
    NEW := make_tuple_indirect(NEW);
    RETURN NEW;
END$$;
== 762a53b9624aa199
CREATE FUNCTION wrap_do_analyze(c INT) RETURNS INT IMMUTABLE LANGUAGE SQL
	AS 'SELECT $1 FROM public.do_analyze()';
== 64c94431ca1cef89
CREATE GROUP regress_priv_group2 WITH ADMIN regress_priv_user1 USER regress_priv_user2;
== a8b8f20e3722029f
CREATE INDEX ON test_jsonb_mutability (JSON_QUERY(js, '$.datetime() ? (@ == $x)' PASSING '12:34'::time AS x));
== 0a3312d463327871
CREATE INDEX ON test_jsonb_mutability (JSON_VALUE(js, '$' DEFAULT random()::int ON ERROR));
== e74f6afbb8cb18da
CREATE INDEX foocover ON foo (f1) INCLUDE (f2,f3);
== 04160085d8cab83f
CREATE INDEX fooi ON foo (f1 DESC);
== 09797f4e9bfd70f1
CREATE LANGUAGE alt_lang1 HANDLER plpgsql_call_handler;
== 2f66e735dfcba060
CREATE MATERIALIZED VIEW mvtest_mv2 AS SELECT * FROM mvtest_mv1
  WHERE col1 = (SELECT LEAST(col1) FROM mvtest_mv1) WITH NO DATA;
== caee81230d0a7ea8
CREATE MATERIALIZED VIEW mvtest_tm AS SELECT type, sum(amt) AS totamt FROM mvtest_t GROUP BY type WITH NO DATA;
== 26ce182bf3463582
CREATE OPERATOR !+! (PROCEDURE = int4pl, LEFTARG = priv_testdomain1, RIGHTARG = priv_testdomain1);
== 3ba2f0521b25b0a8
CREATE OPERATOR !=- (
   rightarg = int8,
   procedure = factorial
);
== 700a12a92423c94f
CREATE OPERATOR ## (
   leftarg = path,
   rightarg = path,
   function = path_inter,
   commutator = ##
);
== c61166257fa89bb5
CREATE OPERATOR #%# (
   leftarg = int8,		-- fail, postfix is no longer supported
   procedure = factorial
);
== 8abc2c14e49ffd25
CREATE OPERATOR #*# (
   leftarg = SETOF int8,
   procedure = factorial
);
== 8e055b8356da8cca
CREATE OPERATOR #@%# (
   rightarg = int8
);
== faa5275ddf0d3d00
CREATE OPERATOR <% (
   leftarg = point,
   rightarg = widget,
   procedure = pt_in_widget,
   commutator = >% ,
   negator = >=%
);
== b2b305d1d4264dc2
CREATE OPERATOR <<< (procedure = op_leak, leftarg = int, rightarg = int,
                     restrict = scalarltsel);
== 7185207636a49240
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <<
);
== 4bbfc374e4240eb2
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <>
);
== 840a2383c0a3bf36
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = ===!!!
);
== a86f5e2fd2face48
CREATE OPERATOR >>> (procedure = leak2, leftarg = integer, rightarg = integer,
                     restrict = scalargtsel);
== c0af644714c6c5c1
CREATE OPERATOR ?= (
    PROCEDURE = int4eq_unsafe,
    LEFTARG = int4,
    RIGHTARG = int4
);
== 5d3115621d6a26c1
CREATE OPERATOR @= (
    LEFTARG = real,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn_real_bool
);
== 8b41371e12bd1f19
CREATE OPERATOR CLASS alt_opc1 FOR TYPE uuid USING hash AS STORAGE uuid;
== 275570db3bcff40b
CREATE OPERATOR CLASS box_ops DEFAULT
	FOR TYPE box USING gist2 AS
	OPERATOR 1	<<,
	OPERATOR 2	&<,
	OPERATOR 3	&&,
	OPERATOR 4	&>,
	OPERATOR 5	>>,
	OPERATOR 6	~=,
	OPERATOR 7	@>,
	OPERATOR 8	<@,
	OPERATOR 9	&<|,
	OPERATOR 10	<<|,
	OPERATOR 11	|>>,
	OPERATOR 12	|&>,
	FUNCTION 1	gist_box_consistent(internal, box, smallint, oid, internal),
	FUNCTION 2	gist_box_union(internal, internal),
	-- don't need compress, decompress, or fetch functions
	FUNCTION 5	gist_box_penalty(internal, internal, internal),
	FUNCTION 6	gist_box_picksplit(internal, internal),
	FUNCTION 7	gist_box_same(box, box, internal);
== 2992081c366b6110
CREATE OPERATOR CLASS evttrigopclass FOR TYPE int USING btree AS STORAGE int;
== ace7ba7f1b0f74dc
CREATE OPERATOR CLASS part_test_int4_ops_bad FOR TYPE int4 USING hash AS
  FUNCTION 2 part_hashint4_error(int4, int8);
== 0c6f10c05c1d3f20
CREATE OPERATOR CLASS ri_i4a_ops FOR TYPE int4[] USING btree AS
    OPERATOR 1 ri_cast.<<<, OPERATOR 2 ri_cast.<<=, OPERATOR 3 ri_cast.===,
    OPERATOR 4 ri_cast.>>=, OPERATOR 5 ri_cast.>>>,
    FUNCTION 1 ri_i4a_cmp(int4[], int4[]);
== 35f1a374d1e93a49
CREATE OPERATOR ri_cast.>>= (LEFTARG = int4[], RIGHTARG = int4[], FUNCTION = ri_i4a_ge);
== f1af73bc917be44b
CREATE OPERATOR schema_op1.#*# (
   rightarg = int8,
   procedure = factorial
);
== 405799470d4a4a3f
CREATE OPERATOR |> (
        PROCEDURE = int8gt,
        LEFTARG = bigint,
        RIGHTARG = bigint,
        NEGATOR = <|,
        COMMUTATOR = <|
);
== 04cbd1d093463af3
CREATE OR REPLACE AGGREGATE myavg (order by numeric)
(
	stype = numeric,
	sfunc = numeric_add
);
== 56e8b843eb4f6cec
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
== 785f70383abb03b4
CREATE OR REPLACE FUNCTION f_leak(text) RETURNS bool
    COST 0.0000001 LANGUAGE plpgsql
    AS 'BEGIN RAISE NOTICE ''f_leak => %'', $1; RETURN true; END';
== 4ad66a63bc5caf5e
CREATE OR REPLACE FUNCTION functest1(a int) RETURNS int LANGUAGE SQL WINDOW AS 'SELECT $1';
== b258693f77996c61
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
== 93246419ca98d3b6
CREATE OR REPLACE FUNCTION leakproof(anyelement)
RETURNS boolean AS
$$
BEGIN
  RETURN true;
END;
$$
LANGUAGE plpgsql STRICT IMMUTABLE LEAKPROOF;
== f6d1d6bf61e51baa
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
== c2ae9b5e81f191a9
CREATE OR REPLACE FUNCTION rngfunc(in f1 int, out f2 int) RETURNS float
AS 'select $1+1' LANGUAGE sql;
== cdb771576d13007b
CREATE OR REPLACE FUNCTION schema_two.add(int, int) RETURNS int LANGUAGE plpgsql
  CALLED ON NULL INPUT
  AS $$ BEGIN RETURN coalesce($1,0) + coalesce($2,0); END; $$;
== 3a8fa29ece702fb7
CREATE OR REPLACE FUNCTION terminate_nothrow(pid int) RETURNS bool
	LANGUAGE plpgsql SECURITY DEFINER SET client_min_messages = error AS $$
BEGIN
	RETURN pg_terminate_backend($1);
EXCEPTION WHEN OTHERS THEN
	RETURN false;
END$$;
== ed030d2714934efa
CREATE OR REPLACE PROCEDURE functest1(a int) LANGUAGE SQL AS 'SELECT $1';
== 4d19d3f639fdf917
CREATE OR REPLACE RECURSIVE VIEW nums (n) AS
    VALUES (1)
UNION ALL
    SELECT n+1 FROM nums WHERE n < 6;
== b6e82b6cef948ccf
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y
  DO INSTEAD (NOTIFY foo; NOTIFY bar);
== 52ded1ce6c2e1209
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y DO ALSO NOTIFY foo;
== ca2e37ddaace5703
CREATE OR REPLACE RULE y_rule AS ON INSERT TO y DO INSTEAD NOTIFY foo;
== af7f3c3fc84b2ab5
CREATE POLICY comment_1 ON comment USING (blog_id < 4);
== f10519dcce451113
CREATE POLICY p1 ON document FOR SELECT USING (true);
== a9fbd02a3141510d
CREATE POLICY p1 ON r2 FOR SELECT USING (true);
== 92162b619ca4ea84
CREATE POLICY p1 ON y1 FOR ALL USING (a % 2 = 0);
== f60c7aba7b1993df
CREATE POLICY p1r ON document AS RESTRICTIVE TO regress_rls_dave
    USING (cid <> 44);
== 2f31f6315b47a55d
CREATE POLICY p2 ON category
    USING (CASE WHEN current_user = 'regress_rls_bob' THEN cid IN (11, 33)
           WHEN current_user = 'regress_rls_carol' THEN cid IN (22, 44)
           ELSE false END);
== 92532c48a2f9fd67
CREATE POLICY p2 ON r1 FOR INSERT WITH CHECK (true);
== cd7884cfbef1de17
CREATE POLICY p2 ON t2 FOR ALL TO PUBLIC USING (a % 2 = 1);
== 1d26fbd577c27ea6
CREATE POLICY p3 ON r2 FOR UPDATE USING (false);
== 9bb9457f12191bf3
CREATE POLICY p4 ON r2 FOR DELETE USING (false);
== e326e99f05447583
CREATE PROCEDURE ptest10(OUT a int, IN b int, IN c int)
LANGUAGE SQL AS $$ SELECT b - c $$;
== 7ebbe3996e5bb723
CREATE PROCEDURE ptest3(y text)
LANGUAGE SQL
AS $$
CALL ptest1(y);
CALL ptest1($1);
$$;
== 762530e7465c1804
CREATE PROCEDURE ptest4a(INOUT a int, INOUT b int)
LANGUAGE SQL
AS $$
SELECT 1, 2;
$$;
== 45eaf8a4da892563
CREATE PROCEDURE ptest6b(a anyelement, out b anyelement, out c anyarray)
LANGUAGE SQL
AS $$
SELECT $1, array[$1];
$$;
== 22aaddab9ec86746
CREATE PROCEDURE ptest8(x text)
BEGIN ATOMIC
END;
== 17941a08e099f796
CREATE PROCEDURE ptest9(OUT a int)
LANGUAGE SQL
AS $$
INSERT INTO cp_test VALUES (1, 'a');
SELECT 1;
$$;
== 574b0ed3b17be5b5
CREATE PROCEDURE ptestx() LANGUAGE SQL STRICT AS $$ INSERT INTO cp_test VALUES (1, 'a') $$;
== ce074dd96dea69cf
CREATE PROCEDURE ptestx(a VARIADIC int[], b OUT int) LANGUAGE SQL
  AS $$ SELECT a[1] $$;
== 99a4266166d13ee8
CREATE PUBLICATION pub1 FOR ALL TABLES WITH (publish_generated_columns = stored);
== 97482ddfb943ff41
CREATE PUBLICATION pub2 FOR ALL TABLES WITH (publish_generated_columns = none);
== 14b9d07c7679e145
CREATE PUBLICATION regress_pub_for_allsequences_alltables FOR ALL SEQUENCES, ALL TABLES;
== cb8a48ddda6d030f
CREATE PUBLICATION testpub5_forschema FOR TABLES IN SCHEMA CURRENT_SCHEMA, "CURRENT_SCHEMA";
== a55ea5c9201ccfde
CREATE PUBLICATION testpub6_forschema FOR TABLES IN SCHEMA "CURRENT_SCHEMA", CURRENT_SCHEMA;
== d0a75f28d0a9bf85
CREATE PUBLICATION testpub_ins_trunct WITH (publish = insert);
== 28daf09b82dc9582
CREATE RECURSIVE VIEW nums (n) AS
    VALUES (1)
UNION ALL
    SELECT n+1 FROM nums WHERE n < 5;
== a65648167d70090c
CREATE ROLE regress_encrypted_password ENCRYPTED PASSWORD 'foo';
== 46477e89abaa7ea5
CREATE ROLE regress_grantor2 ROLE regress_grantor1;
== 3d50cde0aa70c26d
CREATE ROLE regress_hasprivs CREATEROLE LOGIN INHERIT CONNECTION LIMIT 5;
== 8b9fa38bf3154ddb
CREATE ROLE regress_monitor IN ROLE pg_monitor;
== 49658edc22728e7b
CREATE ROLE regress_noiseword SYSID 12345;
== b44eee5ea379869e
CREATE ROLE regress_nosuch_admin_recursive ADMIN regress_nosuch_admin_recursive;
== dea12f76e194b8ba
CREATE ROLE regress_passwd4 PASSWORD NULL;
== c495f232aea76feb
CREATE RULE base_tbl_ins_rule AS ON INSERT TO base_tbl
  WHERE EXISTS (SELECT 1 FROM base_tbl t WHERE t.id = new.id)
  DO INSTEAD
    UPDATE base_tbl SET data = new.data, deleted = false WHERE id = new.id;
== 4255f066ce7e4800
CREATE RULE hat_nosert_all AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (
           NEW.hat_name,
           NEW.hat_color)
        ON CONFLICT
        DO NOTHING
        RETURNING *;
== 8a02247628abb996
CREATE RULE r2 AS ON UPDATE TO x DO INSTEAD
    WITH t AS (SELECT OLD.*) UPDATE y SET a = t.n FROM t;
== 10cd4a6913822786
CREATE SCHEMA AUTHORIZATION CURRENT_ROLE
  CREATE VIEW schema_not_existing.view AS SELECT 1;
== 9b9aa42bbf12dedf
CREATE SCHEMA audit_tbls authorization regress_evt_user;
== 6751263d2e2729b6
CREATE SCHEMA regress_schema_fk
    CREATE TABLE regress_schema_fk.t2 (
        b int,
        a int REFERENCES t1 DEFERRABLE INITIALLY DEFERRED NOT ENFORCED
              REFERENCES t3 DEFERRABLE INITIALLY DEFERRED,
        CONSTRAINT fk FOREIGN KEY (a) REFERENCES t1 NOT DEFERRABLE)

    CREATE TABLE regress_schema_fk.t1 (a int PRIMARY KEY)

    CREATE TABLE t3 (a int PRIMARY KEY)

    CREATE TABLE t4 (
        b int,
        a int REFERENCES t5 NOT DEFERRABLE ENFORCED
              REFERENCES t6 DEFERRABLE INITIALLY IMMEDIATE,
        CONSTRAINT fk FOREIGN KEY (a) REFERENCES t6 DEFERRABLE INITIALLY DEFERRED)

    CREATE TABLE t5 (a int, b int, PRIMARY KEY (a))

    CREATE TABLE t6 (a int, b int, PRIMARY KEY (a));
== 11cc7e270531490c
CREATE SEQUENCE sequence_test10 AS integer MINVALUE -100000 START 1;
== 0b34f5e14c2bb74a
CREATE SEQUENCE sequence_test12 AS smallint INCREMENT -1;
== fd886d56d98b7299
CREATE SEQUENCE sequence_test14 AS smallint MAXVALUE 32767 INCREMENT -1;
== 8eb21158e4c99120
CREATE SEQUENCE sequence_test7 AS bigint;
== cbea0901ed1cfb85
CREATE SEQUENCE sequence_test8 AS integer MAXVALUE 100000;
== 02e74c6a6ad8af81
CREATE SEQUENCE sequence_test9 AS integer INCREMENT BY -1;
== 84fdef5b8ffffc09
CREATE SEQUENCE sequence_testx INCREMENT BY -1 START 10;
== a99db8ba1cded8d1
CREATE SEQUENCE sequence_testx INCREMENT BY 1 MAXVALUE -20;
== 543765177a9627a0
CREATE SEQUENCE sequence_testx INCREMENT BY 1 START -10;
== f228d939e1b5c7d3
CREATE SEQUENCE test_seq1 CACHE 10;
== 4c92f3e403ac70c1
CREATE SERVER s7 TYPE 'oracle' VERSION '17.0' FOREIGN DATA WRAPPER foo OPTIONS (host 'a', dbname 'b');
== d173f6599353b029
CREATE STATISTICS ab1_exprstat_6 ON
  (case a when 1 then true else false end), b FROM ab1;
== 1fede649116874ea
CREATE STATISTICS stats_import.test_stat_mcv (mcv)
  ON name, comp
  FROM stats_import.test;
== ec8f67cb431a45cd
CREATE STATISTICS tst on (tableoid::int+1) from ext_stats_test;
== bd72c48de9156702
CREATE SUBSCRIPTION regress_testsub CONNECTION 'dbname=regress_doesnotexist' PUBLICATION testpub WITH (connect = false, binary = foo);
== 7b02d58a36ab7f4f
CREATE SUBSCRIPTION regress_testsub6 SERVER test_server PUBLICATION testpub WITH (slot_name = NONE, connect = false);
== 99ec331ffdcea8b8
CREATE TABLE ATACC1 (TEST INT
	CHECK (TEST > 0) NO INHERIT);
== ff307afa54ad3ea0
CREATE TABLE ATACC1 (a int, NOT NULL a NO INHERIT);
== 869143ceb769b2de
CREATE TABLE FKTABLE ( ftest1 int CONSTRAINT fktable_ftest1_fkey REFERENCES PKTABLE MATCH FULL ON DELETE CASCADE ON UPDATE CASCADE NOT ENFORCED,
					   ftest2 int );
== 23746a048b253973
CREATE TABLE FKTABLE ( ftest1 int REFERENCES PKTABLE MATCH FULL, ftest2 int );
== 9ea89f00cb7752fa
CREATE TABLE FKTABLE (ftest1 numeric REFERENCES pktable);
== b2196e8173fe1157
CREATE TABLE INSERT_TBL (x INT DEFAULT nextval('insert_seq'),
	y TEXT DEFAULT '-NULL-',
	z INT DEFAULT -1 * currval('insert_seq'),
	CONSTRAINT INSERT_TBL_CON CHECK (x >= 3 AND y <> 'check failed' AND x < 8),
	CHECK (x + z = 0) ENFORCED, /* no change it is a default */
	CONSTRAINT NE_INSERT_TBL_CON CHECK (x + z = 1) NOT ENFORCED);
== e280ee9acbb3d863
CREATE TABLE PKTABLE (ptest1 numeric PRIMARY KEY);
== 50e55eb961d9324c
CREATE TABLE T(pk INT NOT NULL PRIMARY KEY);
== 022492b042de2019
CREATE TABLE TIMESTAMPTZ_TBL (d1 timestamp(2) with time zone);
== 00ce02b891077b97
CREATE TABLE TIMETZ_TBL (f1 time(2) with time zone);
== 786782978bff9608
CREATE TABLE UNIQUE_EN_TBL(i int UNIQUE ENFORCED);
== 8fcaa860fc1af560
CREATE TABLE UNIQUE_NOTEN_TBL(i int UNIQUE NOT ENFORCED);
== 0e2ad7debe7e68f0
CREATE TABLE UNIQUE_TBL (i int UNIQUE NULLS NOT DISTINCT, t text);
== dc7856d3a27f1006
CREATE TABLE a_star (
	class		char,
	a 			int4
);
== eb2e5e834b5629d1
CREATE TABLE bar (i int) TABLESPACE regress_nosuchspace;
== 9ce93fbf8a682ae0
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
== 16fba2b0fc99d5fb
CREATE TABLE cmdata(f1 text COMPRESSION pglz);
== b04b45711aba1b3d
CREATE TABLE cmdata2 (LIKE cmdata_lz4 INCLUDING COMPRESSION);
== 1a73dca0b53309df
CREATE TABLE cmdata2 (f1 int COMPRESSION pglz);
== 633a43e4ed8806dd
CREATE TABLE comment (blog_id integer, message text);
== 473e83a27e84eb20
CREATE TABLE comment_test_child (
  id text CONSTRAINT comment_test_child_fk REFERENCES comment_test);
== 62d7f547f6c68685
CREATE TABLE ctas_ine_tbl AS SELECT 1 / 0 WITH NO DATA;
== a3068bb47dd43af9
CREATE TABLE ctl_stats3_child (LIKE ctl_stats3_parent INCLUDING STATISTICS);
== 64bddc9f68ea73d0
CREATE TABLE ctl_table(a int PRIMARY KEY,
  b varchar COMPRESSION pglz,
  c int GENERATED ALWAYS AS (a * 2) STORED,
  d bigint GENERATED ALWAYS AS IDENTITY,
  e int DEFAULT 1);
== 601cd5b28f7f8f83
CREATE TABLE ctlt1 (LIKE ctlt1 INCLUDING ALL);
== 0a648d15d00e772b
CREATE TABLE ctlt1 (a text CHECK (length(a) > 2) ENFORCED PRIMARY KEY,
	b text CHECK (length(b) > 100) NOT ENFORCED);
== e43e2e2190c47eb7
CREATE TABLE ctlt12_comments (LIKE ctlt1 INCLUDING COMMENTS, LIKE ctlt2 INCLUDING COMMENTS);
== abac786ca556ccdf
CREATE TABLE ctlt12_storage (LIKE ctlt1 INCLUDING STORAGE, LIKE ctlt2 INCLUDING STORAGE);
== 7b543abfe33e6a91
CREATE TABLE ctlt13_like (LIKE ctlt3 INCLUDING CONSTRAINTS INCLUDING INDEXES INCLUDING COMMENTS INCLUDING STORAGE) INHERITS (ctlt1);
== 35706a5d526c6be2
CREATE TABLE cursor (a int);
== 88c12421bc0e7282
CREATE TABLE deferred_excl (
  f1 int,
  f2 int,
  CONSTRAINT deferred_excl_con EXCLUDE (f1 WITH =) INITIALLY DEFERRED
);
== c6fbe72c09fb4d25
CREATE TABLE distinct_hash_2 AS
SELECT DISTINCT (g%1000)::text FROM generate_series(0,9999) g;
== 17722cd488c8d5d3
CREATE TABLE document (
    did         int primary key,
    cid         int references category(cid),
    dlevel      int not null,
    dauthor     name,
    dtitle      text
);
== 13eb913dc1b22951
CREATE TABLE eager_agg_s2 (b int4, c double precision);
== d540d2c4c430286a
CREATE TABLE emp1 (id SERIAL PRIMARY KEY NOT NULL, code int);
== 9137413d5af61ef3
CREATE TABLE fk (a int REFERENCES pk DEFERRABLE INITIALLY IMMEDIATE);
== e357b18db0e6ec8c
CREATE TABLE fk_partitioned_fk_5 (a int, b int,
	FOREIGN KEY (a, b) REFERENCES fk_notpartitioned_pk(a, b) ON UPDATE CASCADE ON DELETE CASCADE DEFERRABLE,
	FOREIGN KEY (a, b) REFERENCES fk_notpartitioned_pk(a, b) MATCH FULL ON UPDATE CASCADE ON DELETE CASCADE)
  PARTITION BY RANGE (a);
== 373f108093cca5d4
CREATE TABLE follower (a int REFERENCES leader ON DELETE CASCADE, b int);
== 0efb5be10e54a57a
CREATE TABLE gtest20 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED CHECK (b < 50));
== 1da1ec86dd7cf8d5
CREATE TABLE gtest20 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL CHECK (b < 50));
== 629b0e52406816c3
CREATE TABLE gtest22a (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a / 2) STORED UNIQUE);
== eab862b3ac2dda00
CREATE TABLE gtest22a (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a / 2) VIRTUAL UNIQUE);
== d9a168473fecbb70
CREATE TABLE gtest23b (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED REFERENCES gtest23a (x));
== a2a57cdf4b92d854
CREATE TABLE gtest23b (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL REFERENCES gtest23a (x));
== 18ef5d63f8465c9f
CREATE TABLE gtest28b (LIKE gtest28a INCLUDING GENERATED);
== cf4669dc036e5060
CREATE TABLE gtest_err_1 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) STORED GENERATED ALWAYS AS (a * 3) STORED);
== 442d24d67c0e8111
CREATE TABLE gtest_err_1 (a int PRIMARY KEY, b int GENERATED ALWAYS AS (a * 2) VIRTUAL GENERATED ALWAYS AS (a * 3) VIRTUAL);
== e74b74afe93ebf41
CREATE TABLE gtest_err_4 (a int PRIMARY KEY, b double precision GENERATED ALWAYS AS (random()) STORED);
== 39ef97c441dd3132
CREATE TABLE gtest_varlena (a varchar, b varchar GENERATED ALWAYS AS (a) STORED);
== fe3bd983b35ee425
CREATE TABLE gtestxx_4 (b int GENERATED ALWAYS AS (a * 2) VIRTUAL, a int NOT NULL);
== accd01a227202291
CREATE TABLE inhf (LIKE inhx INCLUDING DEFAULTS INCLUDING CONSTRAINTS);
== 4d08e18ac2dd0c22
CREATE TABLE inhg (x text, LIKE inhx INCLUDING CONSTRAINTS, y text);
== e53be944dc49fb46
CREATE TABLE inhg (x text, LIKE inhx INCLUDING INDEXES, y text);
== dce65bf7de16e028
CREATE TABLE inhz (x text REFERENCES inhz, LIKE inhx INCLUDING INDEXES);
== 6ce98f349addf1b2
CREATE TABLE itest12 OF itest_type (f1 WITH OPTIONS GENERATED ALWAYS AS IDENTITY);
== 603f6a312c7c07ff
CREATE TABLE itest15 (id integer GENERATED ALWAYS AS IDENTITY NOT NULL);
== dcee95bac76b418b
CREATE TABLE itest15 (id integer GENERATED ALWAYS AS IDENTITY NULL);
== 75a23883ae70638a
CREATE TABLE itest15 (id integer NULL GENERATED ALWAYS AS IDENTITY);
== 6c7e25a4801c640c
CREATE TABLE itest3 (a smallint generated by default as identity (start with 7 increment by 5), b text);
== d2049bf081e0e5bc
CREATE TABLE itest_err_1 (a text generated by default as identity);
== 6539aa7576001757
CREATE TABLE itest_err_2 (a int generated always as identity generated by default as identity);
== 8ca19c429b488e57
CREATE TABLE itest_err_3 (a int default 5 generated by default as identity);
== 5661c8e4da80c182
CREATE TABLE itest_err_4 (a serial generated by default as identity);
== 74a24288cf3fd71b
CREATE TABLE m AS SELECT i AS k, (i || ' v')::text v FROM generate_series(1, 16, 3) i;
== 19507d108ecea217
CREATE TABLE notnull_tbl1 (a INTEGER NOT NULL NOT NULL);
== 1cc05c4510da464c
CREATE TABLE notnull_tbl2 (a INTEGER CONSTRAINT blah NOT NULL, b INTEGER CONSTRAINT blah NOT NULL);
== b7b52f43894a47a0
CREATE TABLE notnull_tbl4 (a INTEGER PRIMARY KEY INITIALLY DEFERRED);
== fa5a9220f2e3af4c
CREATE TABLE p1 PARTITION OF pt FOR VALUES WITH (modulus 4, remainder 0);
== 5b4720649649e154
CREATE TABLE part4 PARTITION OF pa_target DEFAULT
  WITH (autovacuum_enabled=off);
== 390bf0ca41f67d0b
CREATE TABLE part_p2 PARTITION OF part DEFAULT PARTITION BY RANGE(a);
== 020c9d4c4fcbcf8d
CREATE TABLE person (
	name 		text,
	age			int4,
	location 	point
);
== 5813cc00d74050c0
CREATE TABLE persons2 OF person_type (
    id WITH OPTIONS PRIMARY KEY,
    UNIQUE (name)
);
== d952b0b57070aaa6
CREATE TABLE persons3 OF person_type (
    PRIMARY KEY (id),
    name WITH OPTIONS DEFAULT ''
);
== c2a6c7ae1bc0c62d
CREATE TABLE personsx OF person_type (myname WITH OPTIONS NOT NULL);
== 4d205d814fc90507
CREATE TABLE pitest1_p1_like (LIKE pitest1_p1 INCLUDING IDENTITY);
== 8ba436723d3a5478
CREATE TABLE pub_test.testpub_addpk (id int not null, data int);
== 9f620f9ca6df2a99
CREATE TABLE radix_text_tbl AS
    SELECT name AS t FROM road WHERE name !~ '^[0-9]';
== 0065cf6cb9022f4b
CREATE TABLE ref (ab int, cd int);
== f7c5b51b8e3924cb
CREATE TABLE ref1 PARTITION OF ref FOR VALUES IN (1);
== 6d0b90798a114b0b
CREATE TABLE ri_fk_arr (a int2[] REFERENCES ri_pk_arr (k));
== 9a91327e46c7ba6e
CREATE TABLE rowold_tbl (key text, c rowold_comp);
== be26a0dfaf86257b
CREATE TABLE selinto_schema.tbl_withdata3 (a) AS
  EXECUTE data_sel WITH DATA;
== 2bff6fffdb58c0b7
CREATE TABLE some_t (some_col boolean NOT NULL);
== 8db932fc9b5ff544
CREATE TABLE source (sid integer, delta integer) -- no index
  WITH (autovacuum_enabled=off);
== e534247ba776666d
CREATE TABLE stats_ext_tbl (id INT PRIMARY KEY GENERATED BY DEFAULT AS IDENTITY, col TEXT);
== c72ee8c63f48ca0b
CREATE TABLE t2 (num2 int, value text);
== ef7f3d2785f85df7
CREATE TABLE tab_settings_flags AS SELECT name, category,
    'EXPLAIN'          = ANY(flags) AS explain,
    'NO_RESET'         = ANY(flags) AS no_reset,
    'NO_RESET_ALL'     = ANY(flags) AS no_reset_all,
    'NOT_IN_SAMPLE'    = ANY(flags) AS not_in_sample,
    'RUNTIME_COMPUTED' = ANY(flags) AS runtime_computed
  FROM pg_show_all_settings() AS psas,
    pg_settings_get_flags(psas.name) AS flags;
== 91060f3d1956ba3c
CREATE TABLE target (tid integer, balance integer)
  WITH (autovacuum_enabled=off);
== 1a9986b7065b2e58
CREATE TABLE temptest(col) ON COMMIT DELETE ROWS AS SELECT 1;
== 4caf7a1cc9ba001c
CREATE TABLE test15 (LIKE test13 INCLUDING DEFAULTS);
== f5f0c60c638e59bc
CREATE TABLE test_chunk_id (a TEXT, b TEXT STORAGE EXTERNAL);
== 6367107cc9374c57
CREATE TABLE test_ex_constraints (
    c circle,
    EXCLUDE USING gist (c WITH &&)
);
== aabcb35bcf2295d7
CREATE TABLE test_inh_check (a float check (a > 10.2), b float);
== 8a72076e6568e27d
CREATE TABLE test_jsonb_constraints (
	js text,
	i int,
	x jsonb DEFAULT JSON_QUERY(jsonb '[1,2]', '$[*]' WITH WRAPPER)
	CONSTRAINT test_jsonb_constraint1
		CHECK (js IS JSON)
	CONSTRAINT test_jsonb_constraint2
		CHECK (JSON_EXISTS(js::jsonb, '$.a' PASSING i + 5 AS int, i::text AS "TXT", array[1,2,3] as arr))
	CONSTRAINT test_jsonb_constraint3
		CHECK (JSON_VALUE(js::jsonb, '$.a' RETURNING int DEFAULT '12' ON EMPTY ERROR ON ERROR) > i)
	CONSTRAINT test_jsonb_constraint4
		CHECK (JSON_QUERY(js::jsonb, '$.a' WITH CONDITIONAL WRAPPER EMPTY OBJECT ON ERROR) = jsonb '[10]')
	CONSTRAINT test_jsonb_constraint5
		CHECK (JSON_QUERY(js::jsonb, '$.a' RETURNING char(5) OMIT QUOTES EMPTY ARRAY ON EMPTY) >  'a' COLLATE "C")
);
== e49896cca5f9fc45
CREATE TABLE testpub_gencol (a INT, b INT GENERATED ALWAYS AS (a + 1) STORED NOT NULL);
== 4b6882b877921831
CREATE TABLE testpub_tbl5d (a int PRIMARY KEY DEFERRABLE);
== ceadf16c188472a6
CREATE TABLE testschema.asselect TABLESPACE regress_tblspace AS SELECT 1;
== 33b1f4a0409f3239
CREATE TABLE testschema.dflt (a int PRIMARY KEY USING INDEX TABLESPACE pg_default) PARTITION BY LIST (a);
== 542bc37b15461c77
CREATE TABLE testxmlschema.test3
    AS SELECT true c1,
              true::testboolxmldomain c2,
              '2013-02-21'::date c3,
              '2013-02-21'::testdatexmldomain c4;
== 00b6b14e65f88979
CREATE TABLE transition_table_status
(
      level int NOT NULL,
      node_no int NOT NULL,
      status int,
       PRIMARY KEY (level, node_no)
) WITHOUT OIDS;
== f1b941e3302d2b9f
CREATE TABLE ttable1 OF nothing;
== cb74fc3de509e2fc
CREATE TABLE uaccount (
    pguser      name primary key,
    seclv       int
);
== a10c570b61976964
CREATE TABLE unique_tbl (i int UNIQUE DEFERRABLE, t text);
== e5e9fd981a142dd7
CREATE TABLE unknowntab (
	u unknown    -- fail
);
== dad446cb52fb61ba
CREATE TABLE view_base_table (key int PRIMARY KEY, data varchar(20));
== 891a898e783c81a6
CREATE TABLE withoid() WITH (oids = true);
== 40323575736a78c0
CREATE TABLE withoid() WITH (oids);
== 208eb509e0dea170
CREATE TABLE xmldata(data xml);
== c9c48416a92d159c
CREATE TABLESPACE regress_tblspace LOCATION '';
== a830d9f23cabbf0b
CREATE TEMP TABLE arraggtest ( f1 INT[], f2 TEXT[][], f3 FLOAT[]);
== a1281e08524cff59
CREATE TEMP TABLE arrtest2 (i integer ARRAY[4], f float8[], n numeric[], t text[], d timestamp[]);
== 4c82e328a0c73a4d
CREATE TEMP TABLE concur_temp (f1 int, f2 text)
  ON COMMIT PRESERVE ROWS;
== 2acc244252f3ce38
CREATE TEMP TABLE fktable (
        x1      INT4 REFERENCES pktable(id1),
        x2      VARCHAR(4) REFERENCES pktable(id2),
        x3      REAL REFERENCES pktable(id3),
        x4      TEXT,
        x5      INT2
);
== c944f13e32c1ec24
CREATE TEMP TABLE mvtest_temp_t (id int NOT NULL, type text NOT NULL, amt numeric NOT NULL);
== 42d9e4f0110a0b97
CREATE TEMP TABLE pktable (
        id1     INT4 PRIMARY KEY,
        id2     VARCHAR(4) UNIQUE,
        id3     REAL UNIQUE,
        UNIQUE(id1, id2, id3)
);
== 8dbc7a73ff90e180
CREATE TEMP TABLE rows AS
SELECT x, 'txt' || x as y
FROM generate_series(1,3) AS x;
== 68b2b9dcb9f1085c
CREATE TEMP TABLE t2 (ab text primary key);
== 53f4127602f0944b
CREATE TEMP TABLE tasks (
  id INT PRIMARY KEY,
  owner INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL,
  worker INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL,
  checked_by INT REFERENCES users ON UPDATE CASCADE ON DELETE SET NULL
);
== c7261090d03a0832
CREATE TEMP TABLE temptest(col int) ON COMMIT DROP;
== 501457139cd24ed1
CREATE TEMP TABLE temptest(col) ON COMMIT DROP AS SELECT 1;
== 815d3986b50cf5b9
CREATE TEMP TABLE users (
  id INT PRIMARY KEY,
  name VARCHAR NOT NULL
);
== 3cee3ccfc2e3eb44
CREATE TEMPORARY SEQUENCE seq1_temp;
== eabe2eb74ad0a1dc
CREATE TEMPORARY TABLE test_temp(a int not null unique, b TEXT not null, cnt int not null);
== 92967e1b9d5035dc
CREATE TEXT SEARCH CONFIGURATION dummy_tst (COPY=english);
== b9da5e0d0e41edd1
CREATE TEXT SEARCH DICTIONARY addr_ts_dict (template=simple);
== 0bc0f7331b499381
CREATE TEXT SEARCH DICTIONARY thesaurus (
                        Template=thesaurus,
						DictFile=thesaurus_sample,
						Dictionary=english_stem
);
== c29db81ddc8b45f0
CREATE TRANSFORM FOR int LANGUAGE SQL (
    FROM SQL WITH FUNCTION prsd_lextype(internal),
    TO SQL WITH FUNCTION int4recv(internal));
== 71f9645233871642
CREATE TRIGGER alter_table_under_transition_tables_upd_trigger
  AFTER TRUNCATE OR UPDATE ON alter_table_under_transition_tables
  REFERENCING OLD TABLE AS d NEW TABLE AS i
  FOR EACH STATEMENT EXECUTE PROCEDURE
    alter_table_under_transition_tables_upd_func();
== 41031b163d81e359
CREATE TRIGGER city_delete_trig INSTEAD OF DELETE ON city_view
FOR EACH ROW EXECUTE PROCEDURE city_delete();
== 13aa66eac81dd531
CREATE TRIGGER city_insert_trig INSTEAD OF INSERT ON city_view
FOR EACH ROW EXECUTE PROCEDURE city_insert();
== ee5cba944e989de3
CREATE TRIGGER delete_when AFTER DELETE ON main_table
FOR EACH STATEMENT WHEN (true) EXECUTE PROCEDURE trigger_func('delete_when');
== 811eecfe6a2f8a30
CREATE TRIGGER gtest2b BEFORE INSERT OR UPDATE ON gtest26
  FOR EACH ROW
  WHEN (NEW.* IS NOT NULL)  -- error
  EXECUTE PROCEDURE gtest_trigger_func();
== 81b9e16d79e03cb6
CREATE TRIGGER invalid_trig BEFORE TRUNCATE ON main_view
EXECUTE PROCEDURE trigger_func('before_tru_row');
== 31ae8961040e9f07
CREATE TRIGGER merge_ard AFTER DELETE ON target FOR EACH ROW EXECUTE PROCEDURE merge_trigfunc ();
== 76bd4e78c7eb3a37
CREATE TRIGGER modified_any BEFORE UPDATE OF a ON main_table
FOR EACH ROW WHEN (OLD.* IS DISTINCT FROM NEW.*) EXECUTE PROCEDURE trigger_func('modified_any');
== ca9df8b142c22aeb
CREATE TRIGGER my_trigger AFTER UPDATE ON multi_test
  REFERENCING NEW TABLE AS new_test OLD TABLE as old_test
  FOR EACH STATEMENT EXECUTE PROCEDURE multi_test_trig();
== d27bd558c5db1cc4
CREATE TRIGGER some_trig_aftera AFTER UPDATE ON some_t FOR EACH ROW
  WHEN (NOT OLD.some_col AND NEW.some_col)
  EXECUTE PROCEDURE dummy_update_func('aftera');
== ab00dfd6911baec9
CREATE TRIGGER some_trig_afterb AFTER UPDATE ON some_t FOR EACH ROW
  WHEN (NOT NEW.some_col)
  EXECUTE PROCEDURE dummy_update_func('afterb');
== c8c7196cb8e0fbc4
CREATE TRIGGER trig_d1_15 BEFORE UPDATE OR INSERT ON part_d_1_15
   FOR EACH ROW EXECUTE PROCEDURE func_parted_mod_b();
== 1e109dec85aefc49
CREATE TYPE bogus AS ENUM('good');
== c71b65a57bb417be
CREATE TYPE int42 (
   internallength = 4,
   input = int42_in,
   output = int42_out,
   alignment = int4,
   default = 42,
   passedbyvalue
);
== 35ee6cfaa73c42f6
CREATE TYPE myvarchar (
    input = myvarcharin,
    output = myvarcharout,
    alignment = integer,
    storage = main
);
== c285883585a1c7a5
CREATE TYPE sqljsonb_rec AS (a int, t text, js json, jb jsonb, jsa json[]);
== 0a410b792d3ce52e
CREATE TYPE widget (
   internallength = 24,
   input = widget_in,
   output = widget_out,
   typmod_in = numerictypmodin,
   typmod_out = numerictypmodout,
   alignment = double
);
== c778bc7dc7f0fd79
CREATE UNIQUE INDEX concur_exprs_index_pred ON concur_exprs_tab (c1)
  WHERE (c1::text > 500000000::text COLLATE "C");
== 133f1698bea9577c
CREATE UNIQUE INDEX mvtest_tm_type ON mvtest_tm (type);
== 97fb33b755fb8228
CREATE UNIQUE INDEX unique_idx1 ON unique_tbl (i) NULLS DISTINCT;
== b703b91d55e6d522
CREATE UNLOGGED SEQUENCE sequence_test_unlogged;
== 157dfbe204da5b79
CREATE USER MAPPING FOR user SERVER s8 OPTIONS (user 'test', password 'secret');
== 8c8d67718f97a9c5
CREATE VIEW is_json_view AS
SELECT '1' IS JSON AS "any", ('1' || i) IS JSON SCALAR AS "scalar", '[]' IS NOT JSON ARRAY AS "array", '{}' IS JSON OBJECT WITH UNIQUE AS "object" FROM generate_series(1, 3) i;
== bf5280ea709243ab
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
== 9823478619f9b909
CREATE VIEW jsonb_table_view5 AS
SELECT * FROM
	JSON_TABLE(
		jsonb 'null', 'lax $[*]' PASSING 1 + 2 AS a, json '"foo"' AS "b c"
		COLUMNS (
			exists1 bool EXISTS PATH '$.aaa',
			exists2 int EXISTS PATH '$.aaa' TRUE ON ERROR,
			exists3 text EXISTS PATH 'strict $.aaa' UNKNOWN ON ERROR));
== 99c035648fb37947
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
== d226de1b9b102022
CREATE VIEW jsonb_table_view_passing_sublink AS
SELECT *
FROM JSON_TABLE(
	jsonb '[1,2,3]',
	'$[*] ? (@ < $x)'
		PASSING (SELECT 3) AS x
		COLUMNS (a int PATH '$', b bool EXISTS PATH '$ ? (@ == $x - 1)')
	) jt;
== 84c2dc013af70edc
CREATE VIEW key_dependent_view_no_cols AS
   SELECT FROM view_base_table GROUP BY key HAVING length(data) > 0;
== 777a91040d3ed7b1
CREATE VIEW limit_thousand_v_1 AS SELECT thousand FROM onek WHERE thousand < 995
		ORDER BY thousand FETCH FIRST 5 ROWS WITH TIES OFFSET 10;
== 148c280a63b0b7b9
CREATE VIEW limit_thousand_v_2 AS SELECT thousand FROM onek WHERE thousand < 995
		ORDER BY thousand OFFSET 10 FETCH FIRST 5 ROWS ONLY;
== 804a3931fec6f7c5
CREATE VIEW limit_thousand_v_3 AS SELECT thousand FROM onek WHERE thousand < 995
		ORDER BY thousand FETCH FIRST (NULL+1) ROWS WITH TIES;
== 2109a90ca0aaa2f0
CREATE VIEW limit_thousand_v_5 AS SELECT thousand FROM onek WHERE thousand < 995
		ORDER BY thousand FETCH FIRST NULL ROWS ONLY;
== cd79b7e1bbaa038b
CREATE VIEW rw_view1 AS SELECT * FROM base_tbl WHERE a < b
  WITH LOCAL CHECK OPTION;
== d6a7f1ecfdc4bd3f
CREATE VIEW timetz_local_view AS
  SELECT f1 AS dat,
       timezone(f1) AS dat_func,
       f1 AT LOCAL AS dat_at_local,
       f1 AT TIME ZONE current_setting('TimeZone') AS dat_at_tz,
       f1 AT TIME ZONE INTERVAL '00:00' AS dat_at_int
  FROM TIMETZ_TBL
  ORDER BY f1;
== 1769730de995e52d
CREATE VIEW toyemp AS
   SELECT name, age, location, 12*salary AS annualsal
   FROM emp;
== 7c6b3ab6b253782d
CREATE VIEW unspecified_types AS
  SELECT 42 as i, 42.5 as num, 'foo' as u, 'foo'::unknown as u2, null as n;
== 51e4a589b2788bf7
CREATE VIEW v12_temp AS SELECT true FROM v11_temp;
== 4b8638459fb7df93
CREATE VIEW view AS SELECT col2 FROM table2;
== 9a331c3bccbc4336
CREATE VIEW xmlview11 AS SELECT xmlserialize(document '<foo><bar>42</bar></foo>' AS character varying no indent);
== ccaa1516e7fd995b
CREATE domain test_domain_exists as int not null check (value > 0);
== 18f94435df56567a
DEALLOCATE ALL;
== 3c5b7633c29db50b
DEALLOCATE PREPARE q1;
== 8b6892ea7977b772
DECLARE bc BINARY CURSOR FOR SELECT * FROM tenk1;
== 832b7ba1ceb04f2d
DECLARE c1 CURSOR FOR SELECT * FROM uctest a, uctest b WHERE a.f1 = b.f1 + 5 FOR SHARE OF a;
== 4f12c0607759edba
DECLARE c1 INSENSITIVE CURSOR FOR SELECT * FROM uctest;
== 3a98834294b31401
DECLARE c1 NO SCROLL CURSOR FOR SELECT * FROM cursor FOR UPDATE;
== 02726517429dfbfa
DECLARE foo CURSOR WITH HOLD FOR SELECT 1;
== f17c168b522fc41d
DECLARE foo2 CURSOR WITHOUT HOLD FOR SELECT 1;
== 6556df754a64b050
DECLARE rta_cur CURSOR FOR
  WITH w AS (SELECT '(1,\\x4649584d45)'::rta_tab AS r)
  SELECT r::text FROM w
  UNION ALL
  SELECT r::text FROM w;
== 9c9dc67a11879579
DELETE FROM SOURCE WHERE sid = 2;
== 2080aa716dcbe736
DELETE FROM foo
  WHERE f1 > 10
  RETURNING *, f1+112 IN (SELECT q1 FROM int8_tbl) AS subplan,
    EXISTS(SELECT * FROM int4_tbl) AS initplan;
== bb9be5b1bc5a3653
DELETE FROM foo WHERE f1 > 2 RETURNING f3, f2, f1, least(f1,f3);
== 6d8f87f1081d6b8a
DELETE FROM onek WHERE CURRENT OF c1;
== e673924a488c4a66
DELETE FROM target WHERE tid > 100;
== 35ab9d009762391c
DELETE FROM tidrangescan
WHERE substring(ctid::text FROM ',(\d+)\)')::integer > 10 OR substring(ctid::text FROM '\((\d+),')::integer > 2;
== 956c098edcfd98dc
DELETE FROM v1 WHERE snoop(a) AND leakproof(a);
== 49189b18fe0125c5
DISCARD ALL;
== 07d46cca17503101
DISCARD SEQUENCES;
== acb47724d998ee9f
DISCARD TEMP;
== d9d10a33d010035b
DO $$
BEGIN
    FOR r IN 1..1350 LOOP
        DELETE FROM dedup_unique_test_table;
        INSERT INTO dedup_unique_test_table SELECT 1;
    END LOOP;
END$$;
== c81fae6be5f8aa93
DO $$
BEGIN
 SET effective_io_concurrency = 50;
EXCEPTION WHEN invalid_parameter_value THEN
END $$;
== f01fb6f799f1c4ac
DO $$
DECLARE
    objtype text;
    names   text[];
    args    text[];
BEGIN
    FOR objtype IN VALUES
        ('table'), ('index'), ('sequence'), ('view'),
        ('materialized view'), ('foreign table'),
        ('table column'), ('foreign table column'),
        ('aggregate'), ('function'), ('procedure'), ('type'), ('cast'),
        ('table constraint'), ('domain constraint'), ('conversion'), ('default value'),
        ('operator'), ('operator class'), ('operator family'), ('rule'), ('trigger'),
        ('text search parser'), ('text search dictionary'),
        ('text search template'), ('text search configuration'),
        ('policy'), ('user mapping'), ('default acl'), ('transform'),
        ('operator of access method'), ('function of access method'),
        ('publication namespace'), ('publication relation'),
        ('publication excluded relation')
    LOOP
        FOR names IN VALUES ('{eins}'), ('{addr_nsp, zwei}'), ('{eins, zwei, drei}')
        LOOP
            FOR args IN VALUES ('{}'), ('{integer}')
            LOOP
                BEGIN
                    PERFORM pg_get_object_address(objtype, names, args);
                EXCEPTION WHEN OTHERS THEN
                    RAISE WARNING 'error for %,%,%: %', objtype, names, args, sqlerrm;
                END;
            END LOOP;
        END LOOP;
    END LOOP;
END;
$$;
== 584c875d39b4a060
DO $$
DECLARE
    r1 attdrop_test;
    r2 record;
    r3 attdrop_test;
    r3_t attdrop_tail;
    r3_m attdrop_mid;
    r3_z attdrop_tozero;
    r3_a attdrop_toadd;
BEGIN
    r1 = at FROM attdrop_test at WHERE key = 'r1-all-present';
    SELECT * INTO r2 FROM attdrop_test t WHERE key = 'r2-some-nulls';

    r3 = at FROM attdrop_test at WHERE key = 'r3-other-nulls';
    r3_t = tail FROM attdrop_test at WHERE key = 'r3-other-nulls';
    r3_m = r3.mid;
    r3_z = r3.tozero;
    r3_a = r3.toadd;

    -- show plpgsql before drop
    RAISE NOTICE 'r1 before drop: %', r1;
    RAISE NOTICE 'r2 before drop: %', r2;
    RAISE NOTICE 'r3 before drop: %', r3;
    RAISE NOTICE 'r3_* before drop: t: %, m: %, z: %, a: %', r3_t, r3_m, r3_z, r3_a;

    ALTER TABLE attdrop_tail DROP COLUMN t4;
    ALTER TABLE attdrop_mid DROP COLUMN m3;
    ALTER TABLE attdrop_tozero DROP COLUMN z1;
    ALTER TABLE attdrop_toadd DROP COLUMN a2;

    -- show plpgsql after drop
    RAISE NOTICE 'r1 after drop: %', r1;
    RAISE NOTICE 'r2 after drop: %', r2;
    RAISE NOTICE 'r3 after drop: %', r3;
    RAISE NOTICE 'r3_* after drop: t: %, m: %, z: %, a: %', r3_t, r3_m, r3_z, r3_a;
END;
$$;
== e708d72203499636
DO $$
DECLARE
  c refcursor := 'rta_cur';
  v record;
BEGIN
  FETCH c INTO v;
  RAISE NOTICE 'v.r.b: %', (v.r).b;
END;
$$;
== 8ee982e29079bcbe
DO $$
DECLARE
  max_locks int;
BEGIN
  SELECT setting::int INTO max_locks
  FROM pg_settings
  WHERE name = 'max_locks_per_transaction';

  FOR i IN 1..(max_locks + 10) LOOP
    EXECUTE format(
      'CREATE TABLE part_test_%s PARTITION OF part_test
       FOR VALUES FROM (%s) TO (%s)',
      i, (i-1)*1000, i*1000
    );
  END LOOP;
END;
$$;
== b077aa9dad60218d
DO $$
DECLARE
  r record;
BEGIN
  ALTER TYPE rta_type ADD ATTRIBUTE b bytea;
  SELECT '(1,\\x4649584d45)'::rta_type INTO r;
  ROLLBACK AND CHAIN;
  ALTER TYPE rta_type ADD ATTRIBUTE b text;
  RAISE NOTICE 'b is text: %', r;
END;
$$;
== 165ebc99c8248bd8
DO $$
DECLARE
  r1 rta_type;
  r2 rta_type;
  t text;
BEGIN
  r1 := ROW('\x4649584d45')::rta_type;
  ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  r2 := ROW('new')::rta_type;
  r2 := r1;
  RAISE NOTICE 'r2.b: %', r2.b;
  SELECT (r2).b::text INTO t;
  RAISE NOTICE 'via SQL: %', t;
END;
$$;
== 0b848a7adf4b8d6d
DO $$
DECLARE
  v rta_tab[];
  r record;
BEGIN
  v := ARRAY[ROW(1, '\x4649584d45'::bytea)::rta_tab];
  COMMIT AND CHAIN;
  ALTER TABLE rta_tab ALTER COLUMN b TYPE text;
  FOR r IN SELECT * FROM unnest(v) LOOP
    RAISE NOTICE 'r: %', r;
  END LOOP;
END;
$$;
== c4e920c7ffcedb48
DO $$
DECLARE
  xml_declaration text := '<?xml version="1.0" encoding="ISO-8859-1"?>';
  degree_symbol text;
  res xml[];
BEGIN
  -- Per the documentation, except when the server encoding is UTF8, xpath()
  -- may not work on non-ASCII data.  The untranslatable_character and
  -- undefined_function traps below, currently dead code, will become relevant
  -- if we remove this limitation.
  IF current_setting('server_encoding') <> 'UTF8' THEN
    RAISE LOG 'skip: encoding % unsupported for xpath',
      current_setting('server_encoding');
    RETURN;
  END IF;

  degree_symbol := convert_from('\xc2b0', 'UTF8');
  res := xpath('text()', (xml_declaration ||
    '<x>' || degree_symbol || '</x>')::xml);
  IF degree_symbol <> res[1]::text THEN
    RAISE 'expected % (%), got % (%)',
      degree_symbol, convert_to(degree_symbol, 'UTF8'),
      res[1], convert_to(res[1]::text, 'UTF8');
  END IF;
EXCEPTION
  -- character with byte sequence 0xc2 0xb0 in encoding "UTF8" has no equivalent in encoding "LATIN8"
  WHEN undefined_function
  -- unsupported XML feature
  OR feature_not_supported THEN
    RAISE LOG 'skip: %', SQLERRM;
END
$$;
== 5724b288cf08b41e
DO $$
DECLARE curtid tid;
BEGIN
  LOOP
    INSERT INTO brin_summarize VALUES (1) RETURNING ctid INTO curtid;
    EXIT WHEN curtid > tid '(2, 0)';
  END LOOP;
END;
$$;
== c5cf60ce348e08c9
DO $$
DECLARE r record;
BEGIN
    FOR r IN SELECT rtrim(roomno) AS roomno, foo FROM Room ORDER BY roomno
    LOOP
        RAISE NOTICE '%, %', r.roomno, r.comment;
    END LOOP;
END$$;
== ae1a25fdc9830dc9
DO $$ -- use DO to protect -- from psql
  declare r boolean;
  begin
    execute $e$ select 2 !=-- comment
      1 $e$ into r;
    raise info 'r = %', r;
  end;
$$;
== 0c11fef905bdd9d0
DO $$BEGIN EXECUTE format(
	'ALTER DATABASE %I OWNER TO regress_priv_group2', current_catalog); END$$;
== c753fad3081383be
DO LANGUAGE plpgsql $$
BEGIN
MERGE INTO target t
USING source AS s
ON t.tid = s.sid
WHEN MATCHED AND t.balance > s.delta THEN
	UPDATE SET balance = t.balance - s.delta;
END;
$$;
== e5c7d6ec0c2a1b1d
DROP ACCESS METHOD IF EXISTS no_such_am;
== b65d1f3b6d9a686d
DROP AGGREGATE IF EXISTS foo(no_such_type);
== b8bb3be332c86b82
DROP CAST IF EXISTS (text AS text);
== 5fa5cdc5a0aa1920
DROP COLLATION IF EXISTS test0;
== cfcb08aee3aca25b
DROP CONVERSION IF EXISTS no_such_schema.foo;
== 036e26c79049db4f
DROP DOMAIN IF EXISTS no_such_schema.foo;
== 79fa946009834e52
DROP EVENT TRIGGER undroppable;
== 5086c0f6148fcea0
DROP EXTENSION IF EXISTS test_extension_exists;
== 2427b54d675ee3ac
DROP EXTENSION test_extension_exists;
== d8aa01e4f5b2e5b6
DROP FOREIGN DATA WRAPPER IF EXISTS nonexistent;
== e0674e8c62004200
DROP FUNCTION IF EXISTS rowfunc();
== 064f00818b236c85
DROP FUNCTION castfunc(int) CASCADE;
== 5eb1f21b13f287a6
DROP FUNCTION rngfuncr(in f2 int, out f1 int, out text);
== 76c6b9d970496816
DROP FUNCTION set(name);
== f0810212b5bb292d
DROP FUNCTION unbounded;
== 7156abc2645ec6c3
DROP GROUP IF EXISTS regress_test_g1, regress_test_g2;
== 1728f06f0132e53d
DROP INDEX CONCURRENTLY IF EXISTS "concur_index2";
== 998e65d7f68b0a0b
DROP INDEX IF EXISTS test_index_exists;
== fc79e0e34c6c30e8
DROP LANGUAGE IF EXISTS test_language_exists;
== dbdf680c58bafcf8
DROP MATERIALIZED VIEW mv;
== 39d2b83d24449958
DROP OPERATOR !==(bigint, bigint);
== 7a5d7b8f3e7933d7
DROP OPERATOR ###### (int4, NONE);
== a69e9a55438e5be9
DROP OPERATOR CLASS IF EXISTS test_operator_class USING btree;
== 34b1596e525b6d11
DROP OPERATOR FAMILY IF EXISTS test_operator_family USING btree;
== ef33675be2f92f24
DROP OPERATOR IF EXISTS # (NONE, no_such_schema.no_such_type);
== 07d57a1cd9617823
DROP OPERATOR IF EXISTS + (no_such_type, no_such_type);
== 144390687eb71303
DROP OPERATOR IF EXISTS @#@ (int, int);
== 632182ddd8192aac
DROP OPERATOR IF EXISTS no_such_schema.+ (int, int);
== 7d4573eb589302b8
DROP OWNED BY regress_evt_user;
== 0355e6eb144336d7
DROP POLICY p1 ON document;
== 110c5bedede4bb80
DROP POLICY p1 ON r2;
== 9ac2391fd3af0663
DROP PROCEDURE IF EXISTS test_ambiguous_procname;
== 514ef60e29461178
DROP PUBLICATION pub;
== 37f47a397f69f494
DROP ROLE IF EXISTS regress_addr_user;
== 9276539d1a1c7398
DROP ROUTINE IF EXISTS test_ambiguous_procname;
== 8963d87f528f41d6
DROP RULE IF EXISTS foo ON no_such_schema.bar;
== c189b367999acf4e
DROP SCHEMA IF EXISTS test_schema_exists;
== 73228021dfe7ce58
DROP SEQUENCE IF EXISTS no_such_schema.foo;
== 690b4c332d6a99de
DROP SERVER IF EXISTS nonexistent;
== 114a037d66567ed1
DROP SUBSCRIPTION IF EXISTS regress_testsub;
== c79356916574e826
DROP TABLE IF EXISTS source;
== 1b2acc3ac2003bca
DROP TABLE IF EXISTS target;
== eed7f02c143348bd
DROP TABLE cursor;
== bd3dcf8fcae3d910
DROP TABLE pt, ref;
== 12e7af43390b2872
DROP TABLE source, source2;
== d27022ec653f6602
DROP TABLE target, target2;
== a6ede2affc1f68ed
DROP TABLESPACE regress_tblspace;
== 0c901208b2d3d879
DROP TEXT SEARCH CONFIGURATION IF EXISTS no_such_schema.foo;
== c8d315648fc5c3e3
DROP TEXT SEARCH DICTIONARY IF EXISTS no_such_schema.foo;
== 23ac6ebd9b7e1476
DROP TEXT SEARCH PARSER IF EXISTS no_such_schema.foo;
== d21f250f4e212897
DROP TEXT SEARCH TEMPLATE IF EXISTS no_such_schema.foo;
== 3cd761f0562ff5c3
DROP TRIGGER IF EXISTS foo ON no_such_schema.bar;
== 9e4fdfd0f08ea3ad
DROP TYPE IF EXISTS rowold_comp;
== e6f55ddf932ead8a
DROP USER IF EXISTS regress_rls_bob;
== 47a312557db7c9a5
DROP USER MAPPING IF EXISTS FOR user SERVER ss4;
== 905189f1b9761679
DROP VIEW IF EXISTS test_view_exists;
== 567ff1f4f28babca
END;
== 3bd8fa4bc55c35cc
EXPLAIN (COSTS OFF)
SELECT * FROM
  (SELECT empno,
          salary,
          count(*) OVER (ORDER BY salary DESC ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) c
   FROM empsalary) emp
WHERE c <= 3;
== d7a2f8aeec0e1ef1
EXPLAIN (COSTS OFF)
SELECT * FROM
  (SELECT newcnt(ten) OVER (RANGE BETWEEN CURRENT ROW AND CURRENT ROW) c
   FROM tenk1) t
WHERE c = 1;
== 1cf4c866dd11fc24
EXPLAIN (COSTS OFF)
SELECT * FROM not_null_tab
WHERE NOT (id, val) > ANY (SELECT id, val FROM not_null_tab);
== eae3d288cf66d50d
EXPLAIN (COSTS OFF)
SELECT * FROM pred_tab WHERE GREATEST(b, a) IS NULL;
== b608ce4b8d38fd32
EXPLAIN (COSTS OFF)
SELECT * FROM pred_tab t1
    LEFT JOIN pred_tab t2 ON EXISTS
        (SELECT 1 FROM pred_tab t3, pred_tab t4, pred_tab t5, pred_tab t6
         WHERE t1.a = t3.a AND t6.a IS NULL);
== 0fbed2a23c611a5f
EXPLAIN (COSTS OFF)
SELECT * FROM pred_tab t1
    LEFT JOIN pred_tab t2 ON t1.a = 1
    LEFT JOIN pred_tab t3 ON t2.a IS NULL;
== c44e55b25eecff7e
EXPLAIN (COSTS OFF)
SELECT * FROM tenk1
  WHERE tenthous = 1::numeric OR tenthous = 3::int4 OR tenthous = 42::numeric;
== 9992491cf5c409b7
EXPLAIN (COSTS OFF)
SELECT c.cid FROM category c LEFT JOIN document d ON c.cid = d.did;
== 53cf7a4889b04ade
EXPLAIN (COSTS OFF)
SELECT c1.code FROM emp1 c1 LEFT JOIN emp1 c2 ON c1.id = c2.id
WHERE c2.id IS NOT NULL
EXCEPT ALL
SELECT c3.code FROM emp1 c3;
== 4b21cd82f0fe9d95
EXPLAIN (COSTS OFF)
SELECT ten FROM onek WHERE unique1 IN (VALUES (1), (2) OFFSET 1);
== 71faad6df1f554ab
EXPLAIN (COSTS OFF)
SELECT ten FROM onek t WHERE 1.0::integer IN ((VALUES (1), (3)));
== 562d23a1db7a93d5
EXPLAIN (COSTS OFF)
SELECT x.id, y.id FROM fract_t x LEFT JOIN fract_t y USING (id) ORDER BY x.id ASC LIMIT 10;
== 996b53c7811a1084
EXPLAIN (COSTS OFF, VERBOSE)
SELECT two::numeric FROM tenk1 t1
EXCEPT
(SELECT four FROM tenk1 dummy WHERE 1=2
 EXCEPT ALL
 SELECT ten FROM tenk1 t2);
== cec6855d3c5438e0
EXPLAIN (VERBOSE TRUE, COSTS FALSE)
DELETE FROM T WHERE pk BETWEEN 10 AND 20 RETURNING *;
== c99eef81da996657
EXPLAIN (costs off)
MERGE INTO rw_view1 t
  USING (SELECT * FROM generate_series(1,5)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED BY SOURCE THEN DELETE;
== 27953a5cee347e55
EXPLAIN (verbose, costs off)
MERGE INTO tgt t
USING (SELECT *, (SELECT count(*) FROM ref r
                   WHERE r.ab = s.a + s.b
                     AND r.cd = s.c - s.d) cnt
         FROM src s) s
ON t.a = s.a AND t.b < s.cnt
WHEN MATCHED AND t.c > s.cnt THEN
  UPDATE SET (b, c) = (SELECT s.b, s.cnt);
== 3c64fd53029421a0
EXPLAIN SELECT * FROM ft1;
== a6399b1aea282d3d
FETCH ABSOLUTE -1 FROM foo25;
== 384654fa35cf5523
FETCH ABSOLUTE 1 FROM c1;
== d920c94f9314d044
FETCH ALL FROM c;
== c11e0db8355e6539
FETCH FIRST FROM c;
== 107b9ab862b864d0
FETCH FIRST c;
== 245159eff16f39ea
FETCH FORWARD 1 c;
== 52bcb418cdb2f960
FETCH FROM c1;
== 292f9210bc722f83
FETCH LAST c;
== f1c39418040f179a
FETCH PRIOR c;
== be4185512ba21682
GRANT ALL ON ALL ROUTINES IN SCHEMA testns TO PUBLIC;
== 8a73c38c655e563b
GRANT ALL ON TABLESPACE regress_tblspace TO PUBLIC;
== 105de65c6721c071
GRANT ALL ON blog, comment TO regress_rls_bob;
== 4c69f0693c7420c9
GRANT ALL ON deptest1 TO regress_dep_user1 WITH GRANT OPTION;
== 1fe733e8cca42f7d
GRANT ALL ON document TO public;
== 4d777283afbaae9a
GRANT ALL PRIVILEGES ON LANGUAGE sql TO PUBLIC;
== fd406ded93ba102a
GRANT CREATE ON DATABASE regression TO regress_tenant2;
== 2a2ae5873d5f0ecd
GRANT CREATE, USAGE ON SCHEMA regress_roleoption TO PUBLIC;
== 31bd80820bcbf951
GRANT DELETE ON atest3 TO GROUP regress_priv_group2;
== 9858161c9babceac
GRANT INSERT (a,b) ON mtarget TO regress_priv_user4;
== 0d7c1da0ba1ce56d
GRANT INSERT ON atest2 TO regress_priv_user4 GRANTED BY CURRENT_USER;
== 001ea6e1f847b383
GRANT INSERT ON target TO regress_merge_no_privs;
== 66636739b91b8b83
GRANT REFERENCES ON fk_collation_pk TO regress_fk_collation;
== 5697df75dcb344d6
GRANT REFERENCES, SELECT ON fp_pk_alter TO regress_fk_fastpath_role;
== 504ec8e2a437689f
GRANT SELECT ON pg_proc TO CURRENT_USER;
== 6d8a65c25a4a75ab
GRANT SELECT, INSERT ON LARGE OBJECT 1001 TO PUBLIC;
== 9a269d243275f058
GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE ON rls_test_tgt TO public;
== 06c26475df2ca1f1
GRANT TRUNCATE ON atest2 TO regress_priv_user5 GRANTED BY CURRENT_ROLE;
== af7a9c04aad01282
GRANT UPDATE (b) ON mtarget TO regress_priv_user4;
== c5045c4cf9554f7e
GRANT USAGE ON FOREIGN SERVER s1 TO regress_test_role;
== b93195b3d78d2267
GRANT pg_read_all_stats TO regress_priv_user8 WITH SET FALSE;
== edfb66b085656283
GRANT regress_group TO regress_group_direct_manager WITH INHERIT FALSE, ADMIN TRUE;
== 56dde827bcfe6f71
GRANT regress_priv_role TO regress_priv_user1 WITH ADMIN OPTION GRANTED BY CURRENT_ROLE;
== 147fcb3ad4e6ef56
GRANT regress_roleoption_recipient TO regress_roleoption_protagonist WITH INHERIT FALSE, SET TRUE;
== 3f3d3225125c3ec0
GRANT regress_tenant2 TO regress_createrole WITH INHERIT TRUE, SET FALSE;
== ddff55361cb29944
IMPORT FOREIGN SCHEMA s1 LIMIT TO (t1) FROM SERVER s9 INTO public;
== a5340d2b75f759ba
INSERT INTO INT8_TBL VALUES
  ('  123   ','  456'),
  ('123   ','4567890123456789'),
  ('4567890123456789','123'),
  (+4567890123456789,'4567890123456789'),
  ('+4567890123456789','-4567890123456789');
== b27054c461e2fbb2
INSERT INTO VARBIT_SHIFT_TABLE SELECT CAST(v || B'0' AS BIT VARYING(6)) >>1 FROM VARBIT_SHIFT_TABLE;
== e4b598f077631b7d
INSERT INTO a_star (class) VALUES ('a');
== 35cf3b5f2657fe00
INSERT INTO ab1
SELECT x / 10, x / 3,
    '2020-10-01'::timestamp + x * interval '1 day',
    '2020-10-01'::timestamptz + x * interval '1 day'
FROM generate_series(1, 100) x;
== 2e921e66b1dd50e2
INSERT INTO brin_interval_test SELECT (i || ' days')::interval FROM generate_series(100, 140) s(i);
== 9c05a12b69be4199
INSERT INTO comment VALUES
    (1, 'cool blog'),
    (1, 'fun blog'),
    (3, 'crazy blog'),
    (5, 'what?'),
    (4, 'insane!'),
    (2, 'who did it?');
== 0e2d5a9f6e541e16
INSERT INTO cursor VALUES (1);
== 093dbaf3ebc344cd
INSERT INTO document VALUES (3, (SELECT cid from category WHERE cname = 'novel'), 1, 'regress_rls_bob', 'another novel')
    ON CONFLICT (did) DO SELECT WHERE document.dlevel = 2 RETURNING did, dtitle;
== a76837f79736045a
INSERT INTO foo DEFAULT VALUES RETURNING WITH (old AS o, new AS n, old AS o) *;
== f32f8000042bdf22
INSERT INTO itest5 OVERRIDING SYSTEM VALUE VALUES (-1, 'aa');
== 0c7fe078efd8a735
INSERT INTO jspoptest
SELECT '{
	"jsa": [1, "2", null, 4],
	"rec": {"a": "abc", "c": "01.02.2003", "x": 43.2},
	"reca": [{"a": "abc", "b": 456}, null, {"c": "01.02.2003", "x": 43.2}]
}'::json
FROM generate_series(1, 3);
== f3c5940c0c5e457f
INSERT INTO r1 VALUES (10)
    ON CONFLICT ON CONSTRAINT r1_pkey DO UPDATE SET a = 30;
== 7dd1d506243f1326
INSERT INTO ref VALUES(1,2,3);
== f3079ac264fd7a6b
INSERT INTO rls_test_tgt VALUES (5, 'tgt a') ON CONFLICT (a) DO SELECT FOR UPDATE RETURNING *;
== 81899defe2da7103
INSERT INTO source VALUES (2, 5);
== 0bf2ede957a39b6d
INSERT INTO tab_anti SELECT i%3, false FROM generate_series(1,100)i;
== 7daf4a06836b7a1c
INSERT INTO target SELECT generate_series(1000,2500), 0;
== 1523fb129840fc43
LISTEN foo_event;
== dc3655609565d281
LOAD 'plpgsql';
== de0349dcf9c48643
LOCK TABLE ONLY lock_tbl1;
== 4550690c86947357
LOCK TABLE lock_tbl1 * IN ACCESS EXCLUSIVE MODE;
== e151066768594830
LOCK TABLE lock_tbl1 IN ACCESS SHARE MODE;
== dfd794b894be273e
LOCK TABLE lock_tbl1 IN EXCLUSIVE MODE;
== 73f03cf1eed3e8db
LOCK TABLE lock_tbl1 IN ROW EXCLUSIVE MODE;
== c3c24c6d52f730d7
LOCK TABLE lock_tbl1 IN SHARE MODE NOWAIT;
== f7cadbd710f881c8
LOCK TABLE lock_tbl1 IN SHARE UPDATE EXCLUSIVE MODE;
== db085c9dca1cc53c
LOCK lock_tbl1 IN ROW SHARE MODE;
== 2f94412e05344ce3
LOCK lock_tbl1 IN SHARE ROW EXCLUSIVE MODE;
== 61199d9cfda15b52
MERGE INTO ONLY rw_view2 t USING (VALUES (-30), (4)) AS v(a) ON t.a = v.a
  WHEN MATCHED THEN UPDATE SET a = t.a+1;
== 3acfa723062338a3
MERGE INTO document d
USING (SELECT 12 as sdid) s
ON did = s.sdid
WHEN MATCHED THEN
	DELETE
WHEN NOT MATCHED THEN
	INSERT VALUES (12, 11, 1, 'regress_rls_bob', 'another novel');
== b309182155e422b9
MERGE INTO gtestm t USING gtestm AS s ON 2 * t.a = s.b WHEN MATCHED THEN DELETE RETURNING *;
== bde14d130df4968d
MERGE INTO itest15 t
USING (SELECT 20 AS s_a, 'inserted by merge' AS s_b) s
ON t.a = s.s_a
WHEN NOT MATCHED THEN
	INSERT (a, b) OVERRIDING USER VALUE VALUES (s.s_a, s.s_b);
== f92c37f916b62814
MERGE INTO mv t
USING source s
ON t.tid = s.sid
WHEN NOT MATCHED THEN
	INSERT DEFAULT VALUES;
== 414308e222981456
MERGE INTO new_measurement nm
 USING ONLY measurement m ON
      (nm.city_id = m.city_id and nm.logdate=m.logdate)
WHEN MATCHED THEN DELETE;
== ca9a5a29e39b884d
MERGE INTO pa_target t
  USING (SELECT true AS c OFFSET 0) s ON t.tid IS NULL
  WHEN MATCHED THEN
    UPDATE SET val = (SELECT NULL WHERE s.c)
  WHEN NOT MATCHED THEN
    INSERT VALUES (1, 0, 'subplan test');
== 508e9e55baebe389
MERGE INTO ro_view13 AS t USING (VALUES (2, 'Row 2')) AS v(a,b) ON t.a = v.a
  WHEN MATCHED THEN DO NOTHING
  WHEN NOT MATCHED THEN DO NOTHING;
== 9e6ca432c79cc139
MERGE INTO rw_view2 t
  USING (VALUES (4, 'r4'), (5, 'r5'), (6, 'r6')) AS v(a,b) ON aaa = v.a
  WHEN MATCHED AND aaa = 4 THEN DELETE
  WHEN MATCHED THEN UPDATE SET bbb = v.b
  WHEN NOT MATCHED THEN INSERT (aaa) VALUES (v.a)
  WHEN NOT MATCHED BY SOURCE THEN UPDATE SET bbb = 'Not matched by source'
  RETURNING merge_action(), v.*, old, (SELECT new FROM (VALUES ((SELECT new)))), t.*;
== 693bca591a484ad3
MERGE INTO sq_target t
USING sq_source s
ON tid = sid
WHEN MATCHED AND tid >= 2 THEN
    UPDATE SET balance = t.balance + delta
WHEN NOT MATCHED THEN
    INSERT (balance, tid) VALUES (balance + delta, sid)
WHEN MATCHED AND tid < 2 THEN
    DELETE
RETURNING (SELECT abbrev FROM merge_actions
            WHERE action = merge_action()) AS action,
          old.tid AS old_tid, old.balance AS old_balance,
          new.tid AS new_tid, new.balance AS new_balance,
          (SELECT new.balance - old.balance AS delta_balance), t.*,
          CASE merge_action()
              WHEN 'INSERT' THEN 'Inserted '||t
              WHEN 'UPDATE' THEN 'Added '||delta||' to balance'
              WHEN 'DELETE' THEN 'Removed '||t
          END AS description;
== f078933235319e86
MERGE INTO target
USING (SELECT 1)
ON true
WHEN MATCHED THEN
	DO NOTHING;
== 47bb2881aa300e75
MERGE INTO target
USING source
ON target.tid = source.sid
WHEN MATCHED THEN
	UPDATE SET balance = 0;
== 7120aeea47d56aaa
MERGE INTO target
USING target
ON tid = tid
WHEN MATCHED THEN DO NOTHING;
== acc182871a5d16a6
MERGE INTO target t
USING
(SELECT sid, max(delta) AS delta
 FROM source
 GROUP BY sid
 HAVING count(*) = 1
 ORDER BY sid ASC) AS s
ON t.tid = s.sid
WHEN NOT MATCHED THEN
	INSERT (tid, balance) VALUES (s.sid, s.delta);
== b412f6f4a9fe607f
MERGE INTO target t
USING source AS s
ON t.tid = s.sid
WHEN MATCHED THEN /* Terminal WHEN clause for MATCHED */
	DELETE
WHEN MATCHED THEN
	UPDATE SET balance = t.balance - s.delta;
== 18ea3ddd6b8c61eb
MERGE INTO target t
USING source AS s
ON t.tid = s.sid
WHEN NOT MATCHED BY SOURCE THEN
	DELETE
WHEN NOT MATCHED BY TARGET THEN
	INSERT VALUES (s.sid, s.delta)
RETURNING merge_action(), old, new, t.*;
== 5043f648d62fd10f
MERGE INTO wq_target t
USING wq_source s ON t.tid = s.sid
WHEN MATCHED AND t.balance > (SELECT max(balance) FROM target) THEN
	UPDATE SET balance = t.balance + s.balance;
== 5d2ad41c82918e10
MERGE INTO wq_target t
USING wq_source s ON t.tid = s.sid
WHEN NOT MATCHED AND FALSE THEN
	INSERT (tid) VALUES (s.sid);
== 93c427bff821e728
MERGE INTO wq_target t
USING wq_source s ON t.tid = s.sid
WHEN NOT MATCHED BY SOURCE AND s.balance = 100 THEN
	DELETE;
== fb90cfdff79725a8
MERGE into measurement m
 USING new_measurement nm ON
      (m.city_id = nm.city_id and m.logdate=nm.logdate)
WHEN MATCHED AND nm.peaktemp IS NULL THEN DELETE
WHEN MATCHED THEN UPDATE
     SET peaktemp = greatest(m.peaktemp, nm.peaktemp),
        unitsales = m.unitsales + coalesce(nm.unitsales, 0)
WHEN NOT MATCHED THEN INSERT
     (city_id, logdate, peaktemp, unitsales)
   VALUES (city_id, logdate, peaktemp, unitsales);
== 5c8763d835b95202
MOVE BACKWARD 4 c;
== 2d8fd86f94105792
MOVE BACKWARD ALL c;
== 6dea9c8d32aba6a1
MOVE FORWARD ALL c;
== ea66032af643f971
NOTIFY notify_async2;
== abcd316adf8a902c
PREPARE TRANSACTION 'test';
== b6f9c4b63006989e
PREPARE foo (xml) AS SELECT xmlconcat('<foo/>', $1);
== f14444de3b9ed8b9
PREPARE ins(int, int[]) AS INSERT INTO rw_view1 VALUES($1, $2);
== c3937fe5c3561d46
PREPARE q3(text, int, float, boolean, smallint) AS
	SELECT * FROM tenk1 WHERE string4 = $1 AND (four = $2 OR
	ten = $3::bigint OR true = $4 OR odd = $5::int)
	ORDER BY unique1;
== ec4708e05ecd32bb
PREPARE q7(unknown) AS
    SELECT * FROM road WHERE thepath = $1;
== 9aab900969cf9093
PREPARE rta_stmt AS
  SELECT NULL, NULL
  UNION ALL
  SELECT NULL, rta_exec('ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text')
  UNION ALL
  SELECT '(1,\\x4649584d45)'::rta_type::text, NULL;
== 62d2a2bc3760f313
PREPARE test AS UPDATE writetest SET a = 0;
== ba515e3774fd8dfc
REASSIGN OWNED BY regress_tenant TO regress_createrole;
== 0bc7287a56e3f4ac
REFRESH MATERIALIZED VIEW CONCURRENTLY mvtest_mv;
== 98552de4e75d854a
REINDEX (CONCURRENTLY) SYSTEM;
== 75f40aff753341c9
REINDEX (TABLESPACE pg_global) INDEX regress_tblspace_test_tbl_idx;
== a5701487d884ff3b
REINDEX (TABLESPACE regress_tblspace, CONCURRENTLY) TABLE tablespace_table;
== baaf57e297b383a6
REINDEX DATABASE not_current_database;
== 75b884bdaea0e11b
REINDEX INDEX CONCURRENTLY sro_pidx;
== 94e4a50f82a489e7
REINDEX SCHEMA CONCURRENTLY pg_catalog;
== b077824b205c27f5
REINDEX TABLE CONCURRENTLY sro_tab;
== 4544e3f93069b352
RELEASE SAVEPOINT y;
== 800ce50afdcf8bca
RELEASE two;
== 01aa7ceb58a5ad53
REPACK (VERBOSE) clstr_tst (a);
== f6f4f43e1279c512
REPACK clstrpart USING INDEX;
== 7ed71ef0fa27a100
REPACK;
== 1cf533a127b31fbc
RESET ROLE;
== a30d944356c81330
RESET SESSION AUTHORIZATION;
== b969a47b3866ce02
RESET TIME ZONE;
== ac1c953e6d88b7a0
RESET geqo;
== 9acd2c337d7ec4a1
REVOKE ADMIN OPTION FOR regress_priv_user1 FROM regress_priv_user2;
== e7de613c2adf8230
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA testns FROM PUBLIC;
== 7eb200525ae04303
REVOKE ALL ON ALL PROCEDURES IN SCHEMA testns FROM PUBLIC;
== 2e462ae6197360be
REVOKE ALL ON FUNCTION gf1(int) FROM PUBLIC;
== 82f9ea5b5c3a9fbf
REVOKE ALL PRIVILEGES ON LANGUAGE sql FROM PUBLIC;
== dcc798a8ff521885
REVOKE CREATE ON SCHEMA sts_sch1 FROM regress_stats_user1;
== e2ad0f03314b50de
REVOKE DELETE ON datdba_only FROM pg_database_owner;
== 2a1ed4b36c2bb3ec
REVOKE EXECUTE ON PROCEDURE ptest1(text) FROM PUBLIC;
== 7837e414db7d17f0
REVOKE GRANT OPTION FOR SELECT ON atest4 FROM regress_priv_user2 CASCADE;
== 0d63e94b9b26044c
REVOKE INHERIT OPTION FOR regress_tenant2 FROM regress_createrole;
== f3ceff80d86d7c03
REVOKE SELECT ON deptest FROM GROUP regress_dep_group;
== c285c7d943ffaeb5
REVOKE SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, MAINTAIN ON deptest FROM regress_dep_user;
== 1b4888c31f7a457c
REVOKE SET OPTION FOR pg_read_all_settings FROM regress_priv_user8;
== dca0af2dbdba65de
REVOKE TRIGGER ON deptest FROM regress_dep_user;
== eb8a612d4adda849
REVOKE TRUNCATE ON lock_table FROM regress_locktable_user;
== b047227850772c1f
REVOKE USAGE ON TYPE mytype FROM PUBLIC;
== df21684e7d4a7517
REVOKE USAGE on DOMAIN priv_testdomain1 FROM PUBLIC;
== ff2b47284e02be41
ROLLBACK PREPARED 'test';
== 3099953f94832652
ROLLBACK TO SAVEPOINT b;
== 5d4871de620f2f4a
ROLLBACK;
== 2031366c83f8fb93
SAVEPOINT a;
== fd2e1b1c4fb301c8
SECURITY LABEL FOR 'dummy' ON TABLE seclabel_tbl1 IS 'classified';
== f677afa77ada6855
SECURITY LABEL ON TABLE seclabel_tbl1 IS 'classified';
== 642674b3bbb3af00
SELECT	JSON_ARRAYAGG(i),
		JSON_ARRAYAGG(i RETURNING jsonb)
FROM generate_series(1, 5) i;
== 199963650a2b779f
SELECT	JSON_OBJECTAGG('key': 1) IS NULL,
		JSON_OBJECTAGG('key': 1 RETURNING jsonb) IS NULL
WHERE FALSE;
== e9655ef78bce9063
SELECT
	JSON_QUERY(js, '$') AS "unspec",
	JSON_QUERY(js, '$' WITHOUT WRAPPER) AS "without",
	JSON_QUERY(js, '$' WITH CONDITIONAL WRAPPER) AS "with cond",
	JSON_QUERY(js, '$' WITH UNCONDITIONAL ARRAY WRAPPER) AS "with uncond",
	JSON_QUERY(js, '$' WITH ARRAY WRAPPER) AS "with"
FROM
	(VALUES
		(jsonb 'null'),
		('12.3'),
		('true'),
		('"aaa"'),
		('[1, null, "2"]'),
		('{"a": 1, "b": [2]}')
	) foo(js);
== 731ea9f6d652b988
SELECT
	i::text || ':' || COALESCE(v::text, 'NULL') as row,
	logging_agg_strict(v::text)
		over wnd as inverse,
	logging_agg_strict(v::text || CASE WHEN random() < 0 then '?' ELSE '' END)
		over wnd as noinverse
FROM (VALUES
	(1, 'a'),
	(2, 'b'),
	(3, 'c')
) AS t(i, v)
WINDOW wnd AS (ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
ORDER BY i;
== 1a18ee9179bfebb2
SELECT
	js,
	js IS JSON "IS JSON",
	js IS NOT JSON "IS NOT JSON",
	js IS JSON VALUE "IS VALUE",
	js IS JSON OBJECT "IS OBJECT",
	js IS JSON ARRAY "IS ARRAY",
	js IS JSON SCALAR "IS SCALAR",
	js IS JSON WITHOUT UNIQUE KEYS "WITHOUT UNIQUE",
	js IS JSON WITH UNIQUE KEYS "WITH UNIQUE"
FROM
	test_is_json;
== ec582d2b9d684488
SELECT
	p::text || ',' || i::text || ':' ||
		CASE WHEN f THEN COALESCE(v::text, 'NULL') ELSE '-' END as row,
	logging_agg_nonstrict(v) filter(where f) over wnd as nstrict_filt,
	logging_agg_nonstrict_initcond(v) filter(where f) over wnd as nstrict_init_filt,
	logging_agg_strict(v::text) filter(where f) over wnd as strict_filt,
	logging_agg_strict_initcond(v) filter(where f) over wnd as strict_init_filt
FROM (VALUES
	(1, 1, true,  NULL),
	(1, 2, false, 'a'),
	(1, 3, true,  'b'),
	(1, 4, false, NULL),
	(1, 5, false, NULL),
	(1, 6, false, 'c'),
	(2, 1, false, NULL),
	(2, 2, true,  'x'),
	(3, 1, true,  'z')
) AS t(p, i, f, v)
WINDOW wnd AS (PARTITION BY p ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
ORDER BY p, i;
== 9861cc5fe994ec21
SELECT
	p::text || ',' || i::text || ':' || COALESCE(v::text, 'NULL') AS row,
	logging_agg_nonstrict(v) over wnd as nstrict,
	logging_agg_nonstrict_initcond(v) over wnd as nstrict_init,
	logging_agg_strict(v::text) over wnd as strict,
	logging_agg_strict_initcond(v) over wnd as strict_init
FROM (VALUES
	(1, 1, NULL),
	(1, 2, 'a'),
	(1, 3, 'b'),
	(1, 4, NULL),
	(1, 5, NULL),
	(1, 6, 'c'),
	(2, 1, NULL),
	(2, 2, 'x'),
	(3, 1, 'z')
) AS t(p, i, v)
WINDOW wnd AS (PARTITION BY P ORDER BY i ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
ORDER BY p, i;
== d2bc097b31d892b2
SELECT
	pg_has_role('regress_priv_user1', 'pg_database_owner', 'USAGE') as priv,
	pg_has_role('regress_priv_user1', 'pg_database_owner', 'MEMBER') as mem,
	pg_has_role('regress_priv_user1', 'pg_database_owner',
				'MEMBER WITH ADMIN OPTION') as admin;
== f034c1427f7277a6
SELECT
	x, y,
	JSON_QUERY(
		jsonb '[1,2,3,4,5,null]',
		'$[*] ? (@ >= $x && @ <= $y)'
		PASSING x AS x, y AS y
		WITH CONDITIONAL WRAPPER
		EMPTY ARRAY ON EMPTY
	) list
FROM
	generate_series(0, 4) x,
	generate_series(0, 4) y;
== f9c2c8cc91ca24a9
SELECT
    (array_agg(id ORDER BY id DESC NULLS FIRST))[0:5],
    (array_agg(abort_increasing ORDER BY abort_increasing DESC NULLS LAST))[0:5],
    (array_agg(id::text ORDER BY id::text DESC NULLS LAST))[0:5],
    percentile_disc(0.99) WITHIN GROUP (ORDER BY id),
    percentile_disc(0.01) WITHIN GROUP (ORDER BY id),
    percentile_disc(0.8) WITHIN GROUP (ORDER BY abort_increasing),
    percentile_disc(0.2) WITHIN GROUP (ORDER BY id::text),
    rank('00000000-0000-0000-0000-000000000000', '2', '2') WITHIN GROUP (ORDER BY noabort_increasing, id, id::text)
FROM (
    SELECT * FROM abbrev_abort_uuids
    UNION ALL
    SELECT NULL, NULL, NULL, NULL, NULL) s;
== 8209b07444aa1d28
SELECT
    pc.relkind,
    pa.amname,
    CASE WHEN relkind = 't' THEN
        (SELECT 'toast for ' || relname::regclass FROM pg_class pcm WHERE pcm.reltoastrelid = pc.oid)
    ELSE
        relname::regclass::text
    END COLLATE "C" AS relname
FROM pg_class AS pc,
    pg_am AS pa
WHERE pa.oid = pc.relam
   AND pa.amname = 'heap2'
ORDER BY 3, 1, 2;
== 8d8c72d8a41cb320
SELECT
  CASE 'foo'::text
    WHEN 'foo' THEN ARRAY['a', 'b', 'c', 'd'] || enum_range(NULL::casetestenum)::text[]
    ELSE ARRAY['x', 'y']
    END;
== 5ef471ec5d278389
SELECT  interval '0'                       AS "zero",
        interval '1-2' year to month       AS "year-month",
        interval '1 2:03:04' day to second AS "day-time",
        - interval '1-2'                   AS "negative year-month",
        - interval '1 2:03:04'             AS "negative day-time";
== 71112f11d12f3e11
SELECT  thousand
		FROM onek WHERE thousand < 5
		ORDER BY thousand FETCH FIRST 1 ROW WITH TIES;
== 6c60746091e6585a
SELECT  thousand
		FROM onek WHERE thousand < 5
		ORDER BY thousand FETCH FIRST 2 ROW ONLY;
== 935cbaf8c128c2f4
SELECT  thousand
		FROM onek WHERE thousand < 5
		ORDER BY thousand FETCH FIRST ROWS WITH TIES;
== 3b9d1bcddcaccf0a
SELECT  xmltable.*
   FROM (SELECT data FROM xmldata) x,
        LATERAL XMLTABLE('/ROWS/ROW'
                         PASSING data
                         COLUMNS id int PATH '@id',
                                  _id FOR ORDINALITY,
                                  country_name text PATH 'COUNTRY_NAME' NOT NULL,
                                  country_id text PATH 'COUNTRY_ID',
                                  region_id int PATH 'REGION_ID',
                                  size float PATH 'SIZE',
                                  unit text PATH 'SIZE/@unit',
                                  premier_name text PATH 'PREMIER_NAME' DEFAULT 'not specified');
== 3f68de747355866a
SELECT !=- 10;
== 4dab62b82b186195
SELECT $$'' '1' '2'$$::tsvector;
== b8b80891a1fb49b2
SELECT $$'\\as' ab\c ab\\c AB\\\c ab\\\\c$$::tsvector;
== cebf8355afcbfbea
SELECT '-92233720368547758.08'::money / -1::int2;
== e77daf8235b8ef34
SELECT '0'::numeric % '0';
== 589228ea8595f0fd
SELECT '2011-03-27 00:00:00'::timestamp AT TIME ZONE 'MSK';
== dab6c41bce311f9e
SELECT '2020-10-05'::timestamp > '2202020-10-05'::date as f;
== d4a90de6305d7ea7
SELECT '2202020-10-05'::date > '2020-10-05'::timestamp as t;
== 2727a0e64888655e
SELECT '3.4'::numeric UNION SELECT 'foo';
== f09201279685f37e
SELECT '3000000 days'::interval * 1000;
== 152dc545c2a8245e
SELECT '3000000 days'::interval / 0.001;
== e16fde1ebbedae06
SELECT '42'::money * 'inf'::float8;
== 67e9366704f56356
SELECT '4714-11-24 BC'::timestamp < '2020-10-05'::timestamptz as t;
== c555367bbbfc344d
SELECT '878.08'::money / 11::bigint;
== e4026ac0f0e75def
SELECT '<>' IS NOT DOCUMENT;
== 65ca8c274b0b3dbc
SELECT 'ABC'::name ILIKE '_b_' AS "true";
== 96358e665486bee9
SELECT 'Hawkeye' NOT ILIKE 'h%' AS "false";
== 68284f0d58b9794a
SELECT 'NaN'::numeric::int2;
== 8ef2df1720130170
SELECT 'a_c'::bytea LIKE 'a$__'::bytea ESCAPE '$'::bytea AS "true";
== 4b02452dce998bfa
SELECT 'abc'::name LIKE '_b_' AS "true";
== 62d83d965a819c36
SELECT 'abc'::name NOT LIKE '_b_' AS "false";
== a38ec671ca171682
SELECT 'abcdefg' SIMILAR TO '_bcd%' ESCAPE NULL AS null;
== 347969ffcc94c7b8
SELECT 'foo & bar'::tsquery || !!'asd & fg'::tsquery;
== 747ea4a3de8f543d
SELECT 'infinity'::interval::time;
== d5cdde871b763f69
SELECT 'trailing' AS first;
== 46105d329ea96a70
SELECT 'tricky' AS U&"\" UESCAPE '!';
== a955a77565e78bb5
SELECT 'xYz' ~* 'XyZ' COLLATE PG_C_UTF8;
== 2b1a9b01d82d3480
SELECT '൧' !~ '\d' COLLATE PG_C_UTF8;
== 8385ce9d0cf7a218
SELECT (-32768)::int2 * (-1)::int2;
== ed03cc2807b8393d
SELECT (-32768)::int2 / (-1)::int2;
== 14deaf3e9d2908b2
SELECT (@@ f1) AS center
   FROM BOX_TBL;
== de115e94eba95efb
SELECT (SELECT generate_series(1,3) LIMIT 1 OFFSET few.id) FROM few;
== 69420bd1eebf02f7
SELECT (array[1,2])[(SELECT g.i):(SELECT g.i + 1)] FROM generate_series(1, 1) g(i);
== 67eb7c403f398324
SELECT (count(*) OVER (PARTITION BY four ORDER BY ten) +
  sum(hundred) OVER (PARTITION BY four ORDER BY ten))::varchar AS cntsum
  FROM tenk1 WHERE unique2 < 10;
== b9bf5d386f65a95b
SELECT (current_schemas(true))[1] = ('pg_temp_' || beid::text) AS match
FROM pg_stat_get_backend_idset() beid
WHERE pg_stat_get_backend_pid(beid) = pg_backend_pid();
== fac58df198f4c24c
SELECT (time '00:00', time '01:00')
  OVERLAPS (time '00:30', time '01:30') AS "True";
== 97a3b0d9b940d835
SELECT (timestamp without time zone 'tomorrow' > 'now') as "True";
== 08605d6066e92f12
SELECT *
   INTO TABLE ramp
   FROM ONLY road
   WHERE name ~ '.*Ramp';
== ac6b4d3b9f82e1fb
SELECT *
   from a_star*
   WHERE aa < 1000;
== 6862f5dc5878c596
SELECT *
  FROM J1_TBL RIGHT OUTER JOIN J2_TBL USING (i);
== 25f854489b4eaf3b
SELECT *
  FROM J1_TBL t1 (a, b) NATURAL JOIN J2_TBL t2 (a);
== 8aebdee5eae4327d
SELECT *
FROM
	(VALUES ('1'), ('"err"')) vals(js)
		LEFT OUTER JOIN
	JSON_TABLE(vals.js::jsonb, '$' COLUMNS (a int PATH '$' ERROR ON ERROR)) jt
		ON true;
== 236ddd6ba702a3a6
SELECT *
FROM (VALUES (1),(2)) v1(r1)
    LEFT JOIN LATERAL (
        SELECT *
        FROM generate_series(1, v1.r1) AS gs1
        LEFT JOIN LATERAL (
            SELECT *
            FROM generate_series(1, gs1) AS gs2
            LEFT JOIN generate_series(1, gs2) AS gs3 ON TRUE
        ) AS ss1 ON TRUE
        FULL JOIN generate_series(1, v1.r1) AS gs4 ON FALSE
    ) AS ss0 ON TRUE;
== 3d90f1e704acba5b
SELECT * FROM
  (SELECT *,
          count(salary) OVER (PARTITION BY depname || '') c1, -- w1
          row_number() OVER (PARTITION BY depname) rn, -- w2
          count(*) OVER (PARTITION BY depname) c2, -- w2
          count(*) OVER (PARTITION BY '' || depname) c3, -- w3
          ntile(2) OVER (PARTITION BY depname) nt -- w2
   FROM empsalary
) e WHERE rn <= 1 AND c1 <= 3 AND nt < 2;
== adeca05f4b194d6a
SELECT * FROM
(SELECT name, n as s2_n, 2 as s2_2 FROM t2) as s2
NATURAL FULL JOIN
(SELECT name, n as s3_n, 3 as s3_2 FROM t3) s3;
== c30843e989f2f74a
SELECT * FROM (TABLE int2_tbl) AS s (a, b);
== 05f0acd218348236
SELECT * FROM (VALUES (1), (2), (NULL), (4)) t1(a)
WHERE JSON_ARRAY(
    SELECT b FROM (VALUES (1), (2), (3)) t2(b) WHERE b = t1.a
    RETURNING jsonb
) = '[]'::jsonb;
== 217c34dd8bedc0b4
SELECT * FROM (VALUES (1),(2),(3)) v(r), ROWS FROM( rngfunc_sql(10+r,13), rngfunc_mat(11,11) );
== 6473a83117a91406
SELECT * FROM CASE_TBL WHERE NULLIF(f,i) = 2;
== be99c1ea32a95a1f
SELECT * FROM INTERVAL_TBL
   WHERE INTERVAL_TBL.f1 < interval '@ 1 day';
== db6b2769409d7034
SELECT * FROM INTERVAL_TBL
   WHERE INTERVAL_TBL.f1 <= interval '@ 5 hours';
== fc3d3f3a213269d5
SELECT * FROM INTERVAL_TBL
   WHERE INTERVAL_TBL.f1 <> interval '@ 10 days';
== f2004b6e7a945be8
SELECT * FROM JSON_TABLE(
	jsonb '[]', '$'
	COLUMNS (
		NESTED PATH '$' AS a
		COLUMNS (
			b int
		),
		NESTED PATH '$'
		COLUMNS (
			NESTED PATH '$' AS a
			COLUMNS (
				c int
			)
		)
	)
) jt;
== 51d0c9054b27c5b3
SELECT * FROM JSON_TABLE('[]', 'strict $.a' COLUMNS (js2 int PATH '$') EMPTY ON ERROR);
== e2eb7238b4483962
SELECT * FROM JSON_TABLE(jsonb '"a"', '$' COLUMNS (a char(3) EXISTS PATH '$.a'));
== 6d35108de7f05819
SELECT * FROM JSON_TABLE(jsonb '"a"', '$' COLUMNS (a json EXISTS PATH '$.a'));
== 4e0edbf2f680e0fe
SELECT * FROM JSON_TABLE(jsonb '"world"', '$' COLUMNS (item text FORMAT JSON PATH '$' KEEP QUOTES));
== bd798bd71a8b1f9d
SELECT * FROM JSON_TABLE(jsonb '1', '$' COLUMNS (a int exists empty object on error));
== 27091b575e24c473
SELECT * FROM JSON_TABLE(jsonb '1', '$' COLUMNS (a int omit quotes true on error));
== c7e7af255561bc37
SELECT * FROM JSON_TABLE(jsonb '1', '$' COLUMNS (a int true on empty));
== def259f111afbe05
SELECT * FROM JSON_TABLE(jsonb '1', '$' COLUMNS (a int) NULL ON ERROR);
== f87fcf9c565b7de5
SELECT * FROM JSON_TABLE(jsonb '{"d1": "foo"}', '$'
    COLUMNS (js1 oid[] PATH '$.d2' DEFAULT '{1}'::int[]::oid[] ON EMPTY));
== b322951dece285b9
SELECT * FROM JSON_TABLE(jsonb '{}', '$'
    COLUMNS (c bit(3) PATH '$.x' DEFAULT b'10101' ON EMPTY));
== 79656341dfec732b
SELECT * FROM JSON_TABLE(jsonb '{}', '$' PASSING ROW(1, 2) < ROW(3, 4) AS x
	COLUMNS (a bool PATH '$x'));
== f34d5afe27fd5a37
SELECT * FROM ROWS FROM(generate_series(10,11), get_users()) WITH ORDINALITY;
== d2c2339c2fd295c7
SELECT * FROM XMLTABLE (ROW () PASSING null COLUMNS v1 timestamp) AS f (v1, v2);
== 8903cd26e23d0cac
SELECT * FROM XMLTABLE('*' PASSING '<a>a</a>' COLUMNS a xml PATH '.', b text PATH '.', c text PATH '"hi"', d boolean PATH '. = "a"', e integer PATH 'string-length(.)');
== c01ed57a83f81e88
SELECT * FROM XMLTABLE('.' PASSING XMLELEMENT(NAME a) columns a varchar(20) PATH '"<foo/>"', b xml PATH '"<foo/>"');
== ab3fddd48343cb28
SELECT * FROM XMLTABLE(XMLNAMESPACES(DEFAULT 'http://x.y'),
                      '/rows/row'
                      PASSING '<rows xmlns="http://x.y"><row><a>10</a></row></rows>'
                      COLUMNS a int PATH 'a');
== 119206869d290990
SELECT * FROM clstr_expression WHERE -a = -3 ORDER BY -a, b;
== 3409dbfb144bee73
SELECT * FROM document NATURAL JOIN category WHERE f_leak(dtitle) ORDER BY did;
== 1844e5c2b3625ba3
SELECT * FROM document TABLESAMPLE BERNOULLI(50) REPEATABLE(0)
  WHERE f_leak(dtitle) ORDER BY did;
== 14f37aa2bd422e2c
SELECT * FROM document WHERE did = 2;
== 5f61d47a7e6e406e
SELECT * FROM few f1,
  (SELECT unnest(ARRAY[1,2]) FROM few f2 WHERE false OFFSET 0) ss;
== 5ca42330d79c4274
SELECT * FROM information_schema.table_privileges t
	WHERE grantor LIKE 'regress_grantor%' ORDER BY ROW(t.*);
== 12fa630b1c12b681
SELECT * FROM information_schema.views WHERE table_name = 'rw_view1';
== 971065fb775255b4
SELECT * FROM point_tbl WHERE f1 IS NOT NULL ORDER BY f1 <-> '0,1';
== ce68a66957556da6
SELECT * FROM pxtest_rowlock WHERE id = 1 FOR UPDATE NOWAIT;
== 73651cf564d1812e
SELECT * FROM rls_test_src FOR NO KEY UPDATE;
== 504e4fb40bd132c5
SELECT * FROM sj j1, sj j2
WHERE j1.b = j2.b
  AND j1.a = (EXTRACT(DOW FROM current_timestamp(0))/15 + 3)::int
  AND (EXTRACT(DOW FROM current_timestamp(0))/15 + 3)::int = j2.a;
== 5117b6ad187657f5
SELECT * FROM source ORDER BY sid;
== 32668af44193edca
SELECT * FROM t1 FULL JOIN t2 USING (name) FULL JOIN t3 USING (name);
== 2d3501bce7adc65c
SELECT * FROM t1 WHERE f_leak(b) FOR SHARE;
== 2ee1c37e6b631fad
SELECT * FROM t5 ORDER BY c ASC, a ASC;
== 7f038e56c5b0db78
SELECT * FROM target FULL OUTER JOIN source ON (sid = tid);
== 9da16e2b7de672cc
SELECT * FROM target ORDER BY tid;
== fefed99f32e5c352
SELECT * FROM textrange_test WHERE 'e'::text <@ tr;
== 9db90819f734eba0
SELECT -('-2147483647 days'::interval);
== a15219cb4e3e66b0
SELECT -- continued after the following block comments...
/* Deeply nested comment.
   This includes a single apostrophe to make sure we aren't decoding this part as a string.
SELECT 'deep nest' AS n1;
/* Second level of nesting...
SELECT 'deeper nest' as n2;
/* Third level of nesting...
SELECT 'deepest nest' as n3;
*/
Hoo boy. Still two deep...
*/
Now just one deep...
*/
'deeply nested example' AS sixth;
== 78d451f01feb3ce1
SELECT .000_005;
== 01e0c237f7134bec
SELECT /* both embedded and trailing single line */ 'both' AS third;
== 417571e2d07e2352
SELECT /* embedded single line */ 'embedded' AS second;
== 6d7eeea05563cd94
SELECT 1 AS one FROM test_having WHERE 1/a = 1 HAVING 1 < 2;
== 4e78b2bbd4914f67
SELECT 1 AS zero WHERE 1 NOT IN (SELECT 1);
== bbb2961bf11ab490
SELECT 1 IS NOT DISTINCT FROM 2 as "no";
== 7981d8abc46fde9e
SELECT 1 LIMIT generate_series(1,3);
== d77cd78510b1c5d7
SELECT 1.1 AS two UNION (SELECT 2 UNION ALL SELECT 2) ORDER BY 1;
== fe5f96e0fece185e
SELECT 16::numeric + '0/16AE7F7'::pg_lsn;
== 7a8a5976040f9b37
SELECT 1_000.;
== 55ab1eba1fa96d98
SELECT 2 !=/**/ 1, 2 !=/**/ 2;
== bdfd1eb82f5942e3
SELECT 2 - -2 AS four;
== 8e04ecf28962ba1e
SELECT 2 IS DISTINCT FROM null as "yes";
== 5ed10a416291243d
SELECT ARRAY[1.1] || ARRAY[2,3,4];
== 9d02b479e11c62a4
SELECT ARRAY[['a','bc'],['def','hijk']]::text[]::varchar[] AS "{{a,bc},{def,hijk}}";
== 2b9eeb3375230ece
SELECT CASE
  (CASE vol('bar')
    WHEN 'foo' THEN 'it was foo!'
    WHEN vol(null) THEN 'null input'
    WHEN 'bar' THEN 'it was bar!' END
  )
  WHEN 'it was foo!' THEN 'foo recognized'
  WHEN 'it was bar!' THEN 'bar recognized'
  ELSE 'unrecognized' END;
== 773391fd6a7d7022
SELECT CASE 'x' WHEN JSON_OBJECT('a': 'b' RETURNING text) THEN 1 ELSE 0 END;
== a13c62a55c96b5a2
SELECT CASE 1 WHEN 0 THEN 1/0 WHEN 1 THEN 1 ELSE 2/0 END;
== e3309d9f3c095c9f
SELECT CASE WHEN ('2019-12-16T00:00:00.000'::xml) IS DOCUMENT
    THEN (xpath('/*/text()', '2019-12-16T00:00:00.000'::xml))[1]
    ELSE '2019-12-16T00:00:00.000'::xml
END;
== c30805e7c99c441e
SELECT CASE make_ad(1,2)
  WHEN array[2,4]::arrdomain THEN 'wrong'
  WHEN array[2,5]::arrdomain THEN 'still wrong'
  WHEN array[1,2]::arrdomain THEN 'right'
  END;
== beb98b5f50480cc4
SELECT CAST(interval '02:03' AS time) AS "02:03:00";
== 984cbdc89c84befb
SELECT CAST(name 'namefield' AS text) AS "text(name)";
== 1149c2e36e0088a6
SELECT CAST(time '01:02' AS interval) AS "+01:02";
== b838e8b2fc949813
SELECT COUNT(*) FROM (SELECT DISTINCT name FROM road);
== 8b3ab4baa6c10dbc
SELECT COUNT(id) FROM xmltest WHERE xmlexists('/menu/beer' PASSING BY REF data BY REF);
== 7943cd65eb49329d
SELECT COUNT(id) FROM xmltest WHERE xpath_exists('/myns:menu/myns:beer',data,ARRAY[ARRAY['myns','http://myns.com']]);
== f9119864d4c7f46d
SELECT COUNT(id) FROM xmltest, query WHERE xmlexists(expr PASSING BY REF data);
== d5a1c911a991c884
SELECT DISTINCT p.age FROM person* p ORDER BY age using >;
== 7a127c2af879f984
SELECT DISTINCT two, string4, ten
   FROM onek
   ORDER BY two using <, string4 using <, ten using <;
== fff52ca6e6b76709
SELECT EXTRACT(DAY         FROM TIME '2020-05-26 13:30:25.575401');
== 67fadda22e8bcb68
SELECT EXTRACT(DAY FROM DATE 'infinity');
== 3f804039dacbbb5d
SELECT EXTRACT(DECADE FROM INTERVAL '99 y');
== 3036923380dd0ca1
SELECT EXTRACT(HOUR          FROM DATE '2020-08-11');
== 63817b82880da81b
SELECT EXTRACT(MILLENNIUM FROM CURRENT_DATE);
== b07f887d5ec6304f
SELECT EXTRACT(MINUTE        FROM DATE '2020-08-11');
== 502c86ef5c583e4d
SELECT EXTRACT(MONTH         FROM DATE 'infinity');
== 3fb16413499976d3
SELECT EXTRACT(SECOND        FROM DATE '2020-08-11');
== a48515b8906f57dd
SELECT JSON('   1   '::json WITH UNIQUE KEYS);
== 17bd430b4e56272d
SELECT JSON('{ "a" : 1 } ' FORMAT JSON ENCODING UTF8);
== 2df64c7ab85e81f9
SELECT JSON_ARRAY('a',  NULL, 'b' ABSENT ON NULL);
== 251d5dc20e662b95
SELECT JSON_ARRAY(JSON_ARRAY('{ "a" : 123 }' FORMAT JSON RETURNING text));
== e6f77f8f9272ed17
SELECT JSON_ARRAY(RETURNING json FORMAT JSON);
== 4684e6f5118aecbf
SELECT JSON_ARRAY(WITH x AS (SELECT 1) VALUES (TRUE));
== e755ddc57a31954d
SELECT JSON_ARRAYAGG(('111' || i)::bytea FORMAT JSON NULL ON NULL RETURNING varchar(2)) FROM generate_series(1,1) i;
== c7ac4bf9c2daedd2
SELECT JSON_EXISTS(JSON_OBJECT(RETURNING jsonb), '$');
== a535deca2b158bf5
SELECT JSON_EXISTS(jsonb '1', '$' DEFAULT 1 ON ERROR);
== 9973d7160bd72d24
SELECT JSON_OBJECT('a' VALUE 2 + 3);
== e2995ae475351459
SELECT JSON_OBJECT('a': '1', 'b': NULL, 'c': 2 NULL ON NULL);
== 4751da4fd5eca9ca
SELECT JSON_OBJECT('a': JSON_OBJECT('b': 1 RETURNING text) FORMAT JSON);
== 0ad9055298fc7efc
SELECT JSON_OBJECT('a': JSON_OBJECTAGG('b': 1 RETURNING text) FORMAT JSON);
== e80eb7e6ff4f91ae
SELECT JSON_OBJECT('foo': NULL::int FORMAT JSON);
== a8ec1f496f203f8f
SELECT JSON_OBJECT((1::text) VALUE 2);
== d23eede803129786
SELECT JSON_OBJECT(1: 1, '1': NULL ABSENT ON NULL WITH UNIQUE);
== aa7dd8a95778b692
SELECT JSON_OBJECT(1: 1, '1': NULL NULL ON NULL WITH UNIQUE RETURNING jsonb);
== d43d407c2eb1ef6e
SELECT JSON_OBJECT(1: 1, '2': NULL, '1': 1 ABSENT ON NULL WITHOUT UNIQUE);
== 7fbb55c55b1d9187
SELECT JSON_OBJECTAGG(k: v ABSENT ON NULL WITH UNIQUE KEYS)
FROM (VALUES (1, 1), (1, NULL), (2, 2)) foo(k, v);
== 7fc3d734972d4190
SELECT JSON_OBJECTAGG(k: v WITH UNIQUE KEYS RETURNING jsonb)
FROM (VALUES (1, 1), (1, NULL), (2, 2)) foo(k, v);
== dcb7fea9359f8f95
SELECT JSON_QUERY('"a"', '$.a'  RETURNING int DEFAULT (SELECT 1)::oid::int ON ERROR);
== 0b47b6cc0863c60d
SELECT JSON_QUERY('"a"', '$.a'  RETURNING int[] DEFAULT (SELECT '{1}')::oid[]::int[] ON ERROR);
== e70622db6eba2754
SELECT JSON_QUERY(NULL FORMAT JSON, '$');
== 03ee11acabb0b5cd
SELECT JSON_QUERY(jsonb '"123.1"', '$' RETURNING int2 omit quotes error on error);
== ab30cc7cca820604
SELECT JSON_QUERY(jsonb '"123.1"', '$' RETURNING numeric error on error);
== e6a98291fdbb7e7e
SELECT JSON_QUERY(jsonb '"123.1"', '$' RETURNING real error on error);
== 5983a964b3b65544
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING char(3) ERROR ON ERROR);
== 45b39a8f748048dc
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING char(3) OMIT QUOTES ERROR ON ERROR);
== de9caa63f072f648
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING json OMIT QUOTES ERROR ON ERROR);
== ae4a056fc3bac94b
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING text KEEP QUOTES ON SCALAR STRING);
== 871415e90e697761
SELECT JSON_QUERY(jsonb '"aaa"', '$' RETURNING text OMIT QUOTES);
== 25d88ac905b97e08
SELECT JSON_QUERY(jsonb '"aaa"', '$.a' RETURNING char(2) OMIT QUOTES DEFAULT 'bb' ON EMPTY);
== ef878e0cb3abe720
SELECT JSON_QUERY(jsonb '["1"]', '$[*]' WITH UNCONDITIONAL WRAPPER KEEP QUOTES);
== da743b0a192ce968
SELECT JSON_QUERY(jsonb '[1,2,null,"a"]', '$[*]' RETURNING int[] WITH WRAPPER ERROR ON ERROR);
== f85df9524d379558
SELECT JSON_QUERY(jsonb '[1,2]', '$[*]' RETURNING bytea EMPTY OBJECT ON ERROR);
== 62df2bb4bd251d0a
SELECT JSON_QUERY(jsonb '[1,2]', '$[*]' RETURNING json EMPTY OBJECT ON ERROR);
== 8664e737be81ad11
SELECT JSON_QUERY(jsonb '[1]', '$' WITH CONDITIONAL WRAPPER OMIT QUOTES);
== 749c854a82e8d386
SELECT JSON_QUERY(jsonb '[3,4]', '$[*]' RETURNING bigint[] EMPTY OBJECT ON ERROR);
== dad1a9d01f926dc5
SELECT JSON_QUERY(jsonb '[]', '$[*]' EMPTY ARRAY ON EMPTY);
== dab4ccbbce365396
SELECT JSON_QUERY(jsonb '[]', '$[*]' ERROR ON EMPTY EMPTY ARRAY ON ERROR);
== c60b24677b942152
SELECT JSON_QUERY(jsonb '[]', '$[*]' ERROR ON EMPTY NULL ON ERROR);
== 59160e50f725ecbb
SELECT JSON_QUERY(jsonb '{"a": 123}', ('$' || '.' || 'a' || NULL)::date WITH WRAPPER);
== c4c88be25f561534
SELECT JSON_QUERY(jsonb'{"rec": "[1,2]"}', '$.rec' returning int4range keep quotes);
== f6cc1cc726d2a975
SELECT JSON_QUERY(jsonb'{"rec": "{1,2,3}"}', '$.rec' returning int[] keep quotes);
== bcdedd47273d4066
SELECT JSON_QUERY(jsonb'{"rec": "{1,2,3}"}', '$.rec' returning int[] omit quotes);
== a15493c5f56b3a52
SELECT JSON_SCALAR(123);
== 7b05f5edba06ea06
SELECT JSON_SERIALIZE('1' FORMAT JSON);
== b62d9f44208da07d
SELECT JSON_VALUE('null', '$' RETURNING jsonb), JSON_VALUE('123', '$' RETURNING jsonb);
== 6c799a8b3226a1c0
SELECT JSON_VALUE(jsonb '"111"', '$'  RETURNING bit(2) ERROR ON ERROR);
== c905e82658af78b4
SELECT JSON_VALUE(jsonb '"aaa"', '$' RETURNING int ERROR ON ERROR);
== 4014e173d8002b3f
SELECT JSON_VALUE(jsonb '"aaa"', '$' RETURNING json ERROR ON ERROR);
== 1fd3c6967e875989
SELECT JSON_VALUE(jsonb '1', 'lax $.a' NULL ON EMPTY DEFAULT '2' ON ERROR);
== 7ceb66a1527fc008
SELECT JSON_VALUE(jsonb '123', '$' RETURNING bytea ERROR ON ERROR);
== f6a86a701a329d1b
SELECT JSON_VALUE(jsonb 'null', '$c' PASSING 'abc'::name AS c);
== 298ac07f5c51dd5e
SELECT JSON_VALUE(jsonb 'null', '$ts' PASSING time '2018-02-21 12:34:56 +10' AS ts RETURNING time);
== 441d92e05863b59c
SELECT JSON_VALUE(jsonb 'null', '$ts' PASSING timestamp '2018-02-21 12:34:56 +10' AS ts RETURNING timestamp);
== bc31805ad50b87b9
SELECT JSON_VALUE(jsonb '{"d1": "H"}', '$.a2' RETURNING queryfuncs_test_domain DEFAULT '"foo1"'::jsonb::text ON EMPTY);
== 5736ad2c7cd42e65
SELECT JSON_VALUE(jsonb '{}', '$.a' RETURNING numeric(4,1) DEFAULT NULL::numeric ON EMPTY);
== 75fb678a79737b06
SELECT NOT ARRAY[1.1,1.2,1.3] = ARRAY[1.1,1.2,1.3] AS "FALSE";
== 0e1905e507fc1bea
SELECT NULL IS NOT JSON;
== adb5a81ed63b0d40
SELECT NULL::int IS JSON;
== e1caebecd6e37691
SELECT NULL::jd5 IS JSON WITH UNIQUE KEYS;
== cc0bd8337aa85356
SELECT NULL::json IS JSON;
== a1367cb5f2f0ea8a
SELECT NULL::text IS JSON;
== 414850a518d5e2d3
SELECT NULLIF(make_ad(1,2), array[2,3]::arrdomain);
== 96de595c8769e39f
SELECT POSITION('4' IN '1234567890') = '4' AS "4";
== e2bc27168c52be08
SELECT POSITION(B'1101' IN b),
       POSITION(B'11011' IN b),
       b
       FROM BIT_SHIFT_TABLE ;
== c2f756f5d46eb751
SELECT SUBSTRING('a' SIMILAR U&'\00AC' ESCAPE U&'\00A7');
== 9507bacc2c5ef164
SELECT SUBSTRING('abcdefg' FROM 'a#"(b_d)#"%' FOR '#') AS "bcd";
== 25d1d80803bc49b6
SELECT SUBSTRING('abcdefg' SIMILAR NULL ESCAPE '#') IS NULL AS "True";
== 1e8e449ffebf7e1a
SELECT SUBSTRING('string' FROM -10 FOR -2147483646) AS "error";
== 1c8dfa5b3dd7b785
SELECT SUBSTRING(NULL SIMILAR '%' ESCAPE '#') IS NULL AS "True";
== a2e261ad134a4c09
SELECT TRIM(BOTH 'x' FROM 'xxxxxsome Xsxxxxx') = 'some Xs' AS "some Xs";
== f603e126402fe56d
SELECT TRIM(BOTH FROM '  bunch o blanks  ') = 'bunch o blanks' AS "bunch o blanks";
== 2aedd9072d1fade3
SELECT TRIM(LEADING FROM '  bunch o blanks  ') = 'bunch o blanks  ' AS "bunch o blanks  ";
== b0cda3c199ee66cf
SELECT TRIM(TRAILING FROM '  bunch o blanks  ') = '  bunch o blanks' AS "  bunch o blanks";
== 33d2e1ddbe3ab209
SELECT U&' \' UESCAPE '!' AS "tricky";
== a5737795a9fe1822
SELECT a, a::bool FROM JSON_TABLE(jsonb '{"a":1}', '$' COLUMNS (a dint4_0 EXISTS PATH '$.b' FALSE ON ERROR));
== d1d1c3e94663fc38
SELECT a, b, greatest(b, 'CCC') FROM collate_test1 ORDER BY 3;
== 3feb6f09f493c872
SELECT a, b, replace(b COLLATE ignore_accents, 'co', 'ma') FROM test4;
== c076123ed39e524e
SELECT a, coalesce(b, 'foo') FROM collate_test1 ORDER BY 2;
== 47a85579982952db
SELECT a, nullif(b, 'abc') FROM collate_test1 ORDER BY 2;
== fa78b843cefe6a4f
SELECT a,b,c,substring(d for 30), length(d) from clstr_tst;
== 0b9799af20a21dd9
SELECT a.aggfnoid, p.proname
FROM pg_aggregate as a, pg_proc as p
WHERE a.aggserialfn = p.oid AND
    (p.prorettype != 'bytea'::regtype OR p.pronargs != 1 OR
     p.proargtypes[0] != 'internal'::regtype OR
     NOT p.proisstrict);
== 46b4fb55486a4fca
SELECT a.aggfnoid::oid, o.oid
FROM pg_operator AS o, pg_aggregate AS a, pg_proc AS p
WHERE a.aggfnoid = p.oid AND a.aggsortop = o.oid AND
    (oprkind != 'b' OR oprresult != 'boolean'::regtype
     OR oprleft != p.proargtypes[0] OR oprright != p.proargtypes[0]);
== ca1fbc115641ad34
SELECT a.aggfnoid::oid, p.proname, ptr.oid, ptr.proname
FROM pg_aggregate AS a, pg_proc AS p, pg_proc AS ptr
WHERE a.aggfnoid = p.oid AND
    a.aggmtransfn = ptr.oid AND
    (ptr.proretset
     OR NOT (ptr.pronargs =
             CASE WHEN a.aggkind = 'n' THEN p.pronargs + 1
             ELSE greatest(p.pronargs - a.aggnumdirectargs, 1) + 1 END)
     OR NOT binary_coercible(ptr.prorettype, a.aggmtranstype)
     OR NOT binary_coercible(a.aggmtranstype, ptr.proargtypes[0])
     OR (p.pronargs > 0 AND
         NOT binary_coercible(p.proargtypes[0], ptr.proargtypes[1]))
     OR (p.pronargs > 1 AND
         NOT binary_coercible(p.proargtypes[1], ptr.proargtypes[2]))
     OR (p.pronargs > 2 AND
         NOT binary_coercible(p.proargtypes[2], ptr.proargtypes[3]))
     -- we could carry the check further, but 3 args is enough for now
     OR (p.pronargs > 3)
    );
== 876e9251ea77c57a
SELECT a::jd2 IS JSON WITH UNIQUE KEYS as col1 FROM (VALUES('{"a": 1, "a": 2}')) s(a);
== 13d25601080a217d
SELECT a[:], b[:] FROM arrtest_s;
== d6bdda0d61b9d1df
SELECT abort_increasing, abort_decreasing FROM abbrev_abort_uuids ORDER BY abort_decreasing NULLS FIRST OFFSET 20000 - 4;
== c3aa9912adb87938
SELECT abort_increasing, noabort_increasing FROM abbrev_abort_uuids ORDER BY noabort_increasing NULLS FIRST LIMIT 5;
== 76ee7b7edaa722ca
SELECT abs(1) IGNORE NULLS;
== 568886805235a66c
SELECT array_agg(i) OVER w
  FROM generate_series(1,5) i
WINDOW w AS (ORDER BY i ROWS BETWEEN (('foo' < 'foobar')::integer) PRECEDING AND CURRENT ROW);
== cacc09986eb6b2ec
SELECT array_sort('{a,B}'::text[] COLLATE "C");
== acf2be0d271a0f2e
SELECT b.f1, p.f1, b.f1 * p.f1 FROM BOX_TBL b, POINT_TBL p WHERE p.f1[0] BETWEEN 1 AND 1000;
== 3b9f2b05f06c9561
SELECT b.y, sum(a.y) FROM pagg_tab1 a LEFT JOIN pagg_tab2 b ON a.x = b.y GROUP BY b.y ORDER BY 1 NULLS LAST;
== 64f18907c385a2ea
SELECT b1.f1, b2.f1, b1.f1 <^ b2.f1 FROM BOX_TBL b1, BOX_TBL b2;
== d1e5c4e42f02b2e8
SELECT b1.f1, b2.f1, b1.f1 >^ b2.f1 FROM BOX_TBL b1, BOX_TBL b2;
== cefee726160627e3
SELECT backend_type FROM pg_stat_activity
WHERE CASE WHEN COALESCE(usesysid, 10) = 10 THEN terminate_nothrow(pid) END;
== a6eebae01679e1dd
SELECT backend_type, object, context FROM pg_stat_io
  ORDER BY backend_type COLLATE "C", object COLLATE "C", context COLLATE "C";
== 995567009c465c98
SELECT bool '' AS error;
== 6992ad5c8e979826
SELECT c0 FROM ONLY expr_stats_incompatible_test WHERE
(
  upper('x') LIKE ('x'||('[0,1]'::int4range))
  AND
  (c0 IN (0, 1) OR c1)
);
== 1cfc34f46199761b
SELECT char 'c' = char 'c' AS true;
== 75a229c540627ee0
SELECT circle(f1)
   FROM POLYGON_TBL
   WHERE (# f1) >= 3;
== ebdb1faab61e9df5
SELECT class, a
   FROM c_star* x
   WHERE x.c ~ text 'hi';
== 4684f6012dad3b38
SELECT class, c FROM e_star* x WHERE x.c NOTNULL;
== f2d8c07202031146
SELECT class, sum(a) FROM a_star* GROUP BY class ORDER BY class;
== 6a8ccc6628a9992d
SELECT collation for ('foo');
== 0c3f681ab58cc89c
SELECT conname as constraint, obj_description(oid, 'pg_constraint') as comment FROM pg_constraint where conrelid = 'comment_test'::regclass ORDER BY 1, 2;
== 0a5e844403c9bd5d
SELECT count(*) FROM (SELECT CASE WHEN true THEN a ELSE b COLLATE case_insensitive END FROM simplify_collation_t GROUP BY 1);
== 5b3dddc48ddfe64f
SELECT count(*) FROM radix_text_tbl WHERE t ^@	 'Worth';
== 187a105f87a5e20a
SELECT count(*) FROM radix_text_tbl WHERE t ~>~  'Worth                         St  ';
== dbdd97085bcec2bf
SELECT count(*) FROM tenk1 t1 INNER JOIN tenk1 t2
  ON t1.unique1 = CASE WHEN t2.twenty < ALL (SELECT 10000) THEN t2.twenty END;
== 4e7f8fa42a06f552
SELECT count(*) FROM test_tsvector WHERE a @@ any ('{wr,qh}');
== 3d6cea9038ae8072
SELECT ctid FROM tidrangescan WHERE ctid < '(0,0)' LIMIT 1;
== ac1291979d0c9e83
SELECT ctid FROM tidrangescan WHERE ctid > '(1,4)' AND '(1,7)' >= ctid;
== e80f5ca8ed63f684
SELECT ctid, * FROM tidscan WHERE ctid = '(0,2)' OR '(0,1)' = ctid;
== b2ae36fa460f836f
SELECT current_catalog = current_database();
== 99172d09956b9ff3
SELECT current_schema() ~ 'pg_temp' AS is_temp_schema;
== ff398a28f0b8d134
SELECT current_time = current_time(7);
== 34073c12b6e16b37
SELECT current_timestamp = current_timestamp(7);
== 730fcb42b49f2ca2
SELECT d1 - timestamp with time zone '1997-01-02' AS diff
  FROM TIMESTAMPTZ_TBL
  WHERE d1 BETWEEN timestamp with time zone '1902-01-01' AND timestamp with time zone '2038-01-01';
== 6d97e9c95a45d985
SELECT d1 FROM TIMESTAMPTZ_TBL
   WHERE d1 < timestamp with time zone '1997-01-02';
== 93f20aa6b6100d73
SELECT d1 FROM TIMESTAMPTZ_TBL
   WHERE d1 > timestamp with time zone '1997-01-02';
== 9e6d002d9bcfd081
SELECT d1 as "timestamp",
   date_part( 'year', d1) AS year, date_part( 'month', d1) AS month,
   date_part( 'day', d1) AS day, date_part( 'hour', d1) AS hour,
   date_part( 'minute', d1) AS minute, date_part( 'second', d1) AS second
   FROM TIMESTAMP_TBL;
== 7261bfe519a2f1b2
SELECT date '1991-02-03' - time '04:05:06' AS "Subtract Time";
== bd43622d342e0008
SELECT date(now())::text = current_date::text;
== e741df7cca934113
SELECT distinct * FROM (values (jsonb '{}' || ''::text),('{}')) v(j);
== 03aa767ac8c55856
SELECT dup(22, array[44::bigint]);
== 4a2d2df24fa62fbf
SELECT eatarray(rwagg(ARRAY[1.0::real])), eatarray(rwagg(ARRAY[1.0::real]));
== c84303ed3469fab0
SELECT empno, depname, salary, bonus, depadj, MIN(bonus) OVER (ORDER BY empno), MAX(depadj) OVER () FROM(
	SELECT *,
		CASE WHEN enroll_date < '2008-01-01' THEN 2008 - extract(YEAR FROM enroll_date) END * 500 AS bonus,
		CASE WHEN
			AVG(salary) OVER (PARTITION BY depname) < salary
		THEN 200 END AS depadj FROM empsalary
)s;
== 90059b99dd4bfef5
SELECT encode(overlay(E'Th\\000omas'::bytea placing E'\\002\\003'::bytea from 8),'escape');
== 0a73714b7972fba3
SELECT f.f1 ^ '1e200' from FLOAT8_TBL f;
== e717e4283cee291f
SELECT f.f1, ||/f.f1 AS cbrt_f1 FROM FLOAT8_TBL f;
== e23410a8c28ba5cb
SELECT f1 + time '00:01' AS "Illegal" FROM TIME_TBL;
== 3277b601d787008d
SELECT f1 AS "Correlated Field", f3 AS "Second Field"
  FROM SUBSELECT_TBL upper
  WHERE f1 IN
    (SELECT f2 FROM SUBSELECT_TBL WHERE CAST(upper.f2 AS float) = f3);
== 4b566ef811c87b9f
SELECT f1 AS dat,
       f1 AT TIME ZONE 'UTC+10' AS dat_at_tz,
       f1 AT TIME ZONE INTERVAL '-10:00' AS dat_at_int
  FROM TIMETZ_TBL
  ORDER BY f1;
== 78032a6413328f91
SELECT f1 AS five FROM FLOAT8_TBL
  WHERE f1 BETWEEN -1e6 AND 1e6
UNION
SELECT f1 FROM INT4_TBL
  WHERE f1 BETWEEN 0 AND 1000000
ORDER BY 1;
== aff85a3f1c905f8f
SELECT f1,
    date_part('microsecond', f1) AS microsecond,
    date_part('millisecond', f1) AS millisecond,
    date_part('second', f1) AS second,
    date_part('epoch', f1) AS epoch
    FROM INTERVAL_TBL;
== 3b60ea4491a94690
SELECT f1, f1::INTERVAL DAY TO MINUTE AS "minutes",
  (f1 + INTERVAL '1 month')::INTERVAL MONTH::INTERVAL YEAR AS "years"
  FROM interval_tbl;
== bce4b329ec6c375e
SELECT f1, f1::path FROM POLYGON_TBL;
== 03e059310510fba2
SELECT false<=-1 BETWEEN 1 AND 1;
== f794c65223577708
SELECT false>=-1 BETWEEN 1 AND 1;
== 6e2ef48dc495a785
SELECT few.id FROM few ORDER BY id, generate_series(1,3) DESC;
== 89dcfe3bfa4f4ea0
SELECT four FROM tenk1 WHERE FALSE WINDOW w AS (PARTITION BY ten);
== c99af61e0d87dd09
SELECT four, ten/4 as two,
	sum(ten/4) over (partition by four order by ten/4 range between unbounded preceding and current row),
	last_value(ten/4) over (partition by four order by ten/4 range between unbounded preceding and current row)
FROM (select distinct ten, four from tenk1) ss;
== f11b9021aab03d11
SELECT i AS inet, host(i), text(i), family(i) FROM INET_TBL;
== 3bd32aa2b08461fb
SELECT i, ~i AS "~i" FROM inet_tbl;
== 815cd6a1df2db629
SELECT id FROM dist_tab WHERE row_nn IS DISTINCT FROM ROW(1, 5)::dist_row_t;
== d6fbe07977c4df34
SELECT id, author, message FROM blog JOIN comment ON id = blog_id;
== 7d78061f1b986a89
SELECT id, author, message FROM comment JOIN blog ON id = blog_id;
== 4c6dff261f3b8ea4
SELECT indexrelid::regclass::text as index, obj_description(indexrelid, 'pg_class') as comment FROM pg_index where indrelid = 'comment_test'::regclass ORDER BY 1, 2;
== 37ef33c55dd5b2f1
SELECT interval '1 2' day to hour;
== e52cda55a333ab48
SELECT interval '1 2' day to minute;
== 9316c86a283ef598
SELECT interval '1 2' hour to minute;
== ab2c16c1454144d5
SELECT interval '1 2' minute to second;
== 691cc8699ad1c115
SELECT interval '1' year to month;
== 0d1a0ad858b6334f
SELECT interval '1' year;
== b387524267b45b7e
SELECT interval '1.234' second(2);
== 9e1e548ea4e830cb
SELECT interval '2' month;
== a9c519b887456dc4
SELECT interval '3' day;
== adc7463c983a7700
SELECT interval 'infinity' * 0;
== 904d7b78608d3308
SELECT interval 'infinity' / 'nan';
== f92a4d865df5d9cc
SELECT interval(0) '1 day 01:23:45.6789';
== 043cb3b28a1a3e44
SELECT json_agg(q ORDER BY x NULLS FIRST, y)
  FROM rows q;
== 4ecc369298a75277
SELECT json_object_agg(DISTINCT 'a', 'abc');
== 84aa05820bf87c95
SELECT json_value('"aaa"', path RETURNING json) FROM jsonpaths;
== 5a56305d78f1dd80
SELECT jsonb '{"a":null, "b":"qq"}' ?& '{}'::text[];
== 62fee21d56f5f2c5
SELECT jsonb '{"a":null, "b":"qq"}' ?& ARRAY['a','b'];
== bcedc0bdab7d2963
SELECT jsonb_typeof('"1.0"') AS string;
== 5a7187cc58cca822
SELECT jsonb_typeof('[]') AS array;
== b697fc90d047f75b
SELECT jsonb_typeof('{}') AS object;
== a5ef19eadfec20ba
SELECT key, av, avw, (av).*, (avw).* FROM attview_ref ORDER BY key DESC;
== df91ca5d59d6fa95
SELECT key, count(*) FROM (SELECT (jsonb_each(j)).key FROM testjsonb) AS wow GROUP BY key ORDER BY count DESC, key;
== a33b23cd11907c05
SELECT l.s, b.f1 FROM LINE_TBL l, BOX_TBL b WHERE l.s ?# b.f1;
== bbd061b8108415b4
SELECT last_value, is_called, page_lsn <= pg_current_wal_lsn() as lsn FROM pg_get_sequence_data('test_seq1');
== a61d827952d6f217
SELECT length(current_timestamp::text) >= length(current_timestamp(0)::text);
== 7a59fa17a61e3fb2
SELECT localtime = localtime(7);
== 4829990a36a64105
SELECT localtimestamp = localtimestamp(7);
== 6285caf530f10018
SELECT locktype, mode FROM pg_locks WHERE pid = pg_backend_pid() AND mode = 'SIReadLock';
== bf923dc0db80993f
SELECT m.*
FROM (VALUES (1, 0, 0), (3, 0, 20), (4, 100, 10)) AS v(sid, balance, delta),
LATERAL (SELECT action, tid, new_balance FROM merge_into_sq_target(sid, balance, delta)) m;
== 636e9dfbe19b1364
SELECT member::regrole::text, CASE WHEN grantor = 10 THEN 'BOOTSTRAP SUPERUSER' ELSE grantor::regrole::text END FROM pg_auth_members WHERE roleid = 'regress_group'::regrole ORDER BY 1, 2;
== 05edcd2dc7ffcd8a
SELECT merge_action() FROM sq_target;
== 638fe520a8b7be77
SELECT mode FROM pg_locks
WHERE relation = 'stats_import.test'::regclass AND
      pid = pg_backend_pid() AND granted;
== 7289ac85c23574c3
SELECT name FROM tab_settings_flags
  WHERE category ~ '^Query Tuning' AND NOT explain
  ORDER BY 1;
== a5900fb5b7410e0e
SELECT name,
       orbit,
       first_value(orbit) IGNORE NULLS OVER w,
       last_value(orbit) IGNORE NULLS OVER w,
       nth_value(orbit, 2) IGNORE NULLS OVER w,
       lead(orbit, 1) IGNORE NULLS OVER w AS lead_ignore,
       lag(orbit, 1) IGNORE NULLS OVER w AS lag_ignore
FROM planets
WINDOW w AS (ORDER BY name ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING)
;
== e5d7ce7b93dc397c
SELECT name, #thepath FROM iexit ORDER BY name COLLATE "C", 2;
== 746bdd87cfbc1000
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
== b6f4b23e2704ba9c
SELECT normalize(U&'\0061\0308\24D1c', NFKC) = U&'\00E4bc' COLLATE "C" AS test_nfkc;
== ff521ec6491ed4c5
SELECT normalize(U&'\00E4\24D1c', NFKD) = U&'\0061\0308bc' COLLATE "C" AS test_nfkd;
== 9f1cc9758709f90b
SELECT normalize(U&'\00E4bc', NFC) = U&'\00E4bc' COLLATE "C" AS test_nfc_idem;
== 0401985253c31bcc
SELECT now()::time::text = localtime::text;
== bbcad9168ee67be9
SELECT now()::timestamp::text = localtimestamp::text;
== 23151c1575f52f83
SELECT now()::timetz::text = current_time::text;
== 9908961e45d99423
SELECT num, val,
    val IS NFC NORMALIZED AS NFC,
    val IS NFD NORMALIZED AS NFD,
    val IS NFKC NORMALIZED AS NFKC,
    val IS NFKD NORMALIZED AS NFKD
FROM
  (VALUES (1, U&'\00E4bc'),
          (2, U&'\0061\0308bc'),
          (3, U&'\00E4\24D1c'),
          (4, U&'\0061\0308\24D1c'),
          (5, '')) vals (num, val)
ORDER BY num;
== 494d2624fa0d62d0
SELECT num_nulls(1, 2, NULL::text, NULL::point, '', int8 '9', 1.0 / NULL);
== 0216b4ec6747959a
SELECT num_nulls(VARIADIC '{}'::int[]);
== c0aa5dbbd7d16887
SELECT num_nulls(VARIADIC NULL::text[]);
== 89ab9b3245699401
SELECT nummultirange() && nummultirange();
== 5b938ea38095005c
SELECT oid::regprocedure, provariadic::regtype, proargtypes::regtype[]
FROM pg_proc
WHERE provariadic != 0
AND case proargtypes[array_length(proargtypes, 1)-1]
	WHEN '"any"'::regtype THEN '"any"'::regtype
	WHEN 'anyarray'::regtype THEN 'anyelement'::regtype
	WHEN 'anycompatiblearray'::regtype THEN 'anycompatible'::regtype
	ELSE (SELECT t.oid
		  FROM pg_type t
		  WHERE t.typarray = proargtypes[array_length(proargtypes, 1)-1])
	END IS DISTINCT FROM provariadic;
== 65ffe77ffa9cb626
SELECT overlay(B'0101011100' placing '101' from 6);
== 2e8e51c4bf7300f2
SELECT p.* FROM POINT_TBL p
   WHERE p.f1 <@ path '[(0,0),(-10,0),(-10,10)]';
== 8a96c8dd8ca3cd9d
SELECT p.name, name(p.hobbies) FROM person* p;
== 9da45cfa6dd9d389
SELECT p.name, p.age FROM person* p ORDER BY age using >, name;
== aa9b29b725471c61
SELECT p1.oid, p1.proname
FROM pg_proc as p1
WHERE p1.prolang = 0 OR p1.prorettype = 0 OR
       p1.pronargs < 0 OR
       p1.pronargdefaults < 0 OR
       p1.pronargdefaults > p1.pronargs OR
       array_lower(p1.proargtypes, 1) != 0 OR
       array_upper(p1.proargtypes, 1) != p1.pronargs-1 OR
       0::oid = ANY (p1.proargtypes) OR
       procost <= 0 OR
       CASE WHEN proretset THEN prorows <= 0 ELSE prorows != 0 END OR
       prokind NOT IN ('f', 'a', 'w', 'p') OR
       provolatile NOT IN ('i', 's', 'v') OR
       proparallel NOT IN ('s', 'r', 'u');
== aa7368249942c51b
SELECT p1.oid, p1.proname
FROM pg_proc as p1
WHERE p1.prorettype = 'internal'::regtype AND NOT
    'internal'::regtype = ANY (p1.proargtypes);
== 05f96a6cea9c9501
SELECT p1.oid, p1.proname, p1.proargtypes, p1.proallargtypes, p1.proargmodes
FROM pg_proc as p1
WHERE proallargtypes IS NOT NULL AND
  ARRAY(SELECT unnest(proargtypes)) <>
  ARRAY(SELECT proallargtypes[i]
        FROM generate_series(1, array_length(proallargtypes, 1)) g(i)
        WHERE proargmodes IS NULL OR proargmodes[i] IN ('i', 'b', 'v'));
== fcaa744e6f634a34
SELECT parse_ident(' first . "  second  " ."   third   ". "  ' || repeat('x',66) || '"')::name[];
== 36cc57456ce3abd5
SELECT parse_ident('foo.boo[]', strict => false);
== 9e28894558277841
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.22::real,
    'most_common_vals', '{2,1,3}'::text,
    'most_common_freqs', '{0.2,0.1}'::double precision[]
    );
== 3bb2263557fdfb53
SELECT pg_describe_object(refclassid,refobjid,refobjsubid) as ref, deptype
FROM pg_depend
WHERE classid = 'pg_operator'::regclass AND
      objid = '===(bool,bool)'::regoperator
ORDER BY 1;
== 2a719e0af664455e
SELECT pg_typeof(JSON('123'));
== 94992d875ce6da90
SELECT pg_typeof(JSON_SERIALIZE(NULL));
== 9f268502040eeba0
SELECT plainto_tsquery('english', 'foo bar') || !!plainto_tsquery('english', 'asd fg');
== 15dd7cecd56ccf1e
SELECT q1 FROM int8_tbl INTERSECT (((SELECT q2 FROM int8_tbl UNION ALL SELECT q2 FROM int8_tbl))) ORDER BY 1;
== 0cc0233b0ef006b0
SELECT q2 FROM int8_tbl INTERSECT ALL SELECT q1 FROM int8_tbl ORDER BY 1;
== cea5529000c7de61
SELECT r0.routine_name, r1.routine_name
  FROM information_schema.routine_routine_usage rru
       JOIN information_schema.routines r0 ON r0.specific_name = rru.specific_name
       JOIN information_schema.routines r1 ON r1.specific_name = rru.routine_name
  WHERE r0.routine_schema = 'temp_func_test' AND
        r1.routine_schema = 'temp_func_test'
  ORDER BY 1, 2;
== b107cfc0d5d3f100
SELECT random('2024-12-31'::timestamp, 'infinity'::timestamp);
== 0d49fb03148fa56e
SELECT rank() RESPECT NULLS OVER () FROM planets;
== 1dd156bf986314fa
SELECT regexp_matches('foobarbequebaz', $re$(bar)(.+)?(beque)$re$);
== 32076874902d0afc
SELECT regexp_matches('foobarbequebaz', $re$(bar)(beque){2,1}$re$);
== a1de7fbb83de7a8c
SELECT regexp_matches('foobarbequebazilbarfbonk', $re$(b[^b]+)(b[^b]+)$re$, 'g');
== 82f4e595294eb8f9
SELECT regexp_split_to_array('the quick brown fox jumps over the lazy dog', $re$\s*$re$);
== 0ac4ebce5f6d588e
SELECT regexp_split_to_array('the quick brown fox jumps over the lazy dog', $re$\s+$re$);
== 5ecdc43002f764f3
SELECT relid, parentrelid, level FROM pg_partition_tree('concur_reindex_part_index')
  ORDER BY relid, level;
== bf9fac2ee583b741
SELECT relname, old.level, old.relkind, old.relfilenode = new.relfilenode FROM old_cluster_info AS old JOIN new_cluster_info AS new USING (relname) ORDER BY relname COLLATE "C";
== b14bcbab75f7694c
SELECT replace('yabadoo', 'bad', '') AS "yaoo";
== ac095faa098b1f01
SELECT routine_name, ordinal_position, parameter_name, parameter_default
    FROM information_schema.parameters JOIN information_schema.routines USING (specific_schema, specific_name)
    WHERE routine_schema = 'temp_func_test' AND routine_name ~ '^functest_is_'
    ORDER BY 1, 2;
== 7a4ed189412c8810
SELECT row_to_json(q)
FROM (SELECT $$a$$ || x AS b,
         y AS c,
         ARRAY[ROW(x.*,ARRAY[1,2,3]),
               ROW(y.*,ARRAY[4,5,6])] AS z
      FROM generate_series(1,2) x,
           generate_series(4,5) y) q;
== 80d70fff9f824cbb
SELECT s FROM LINE_TBL WHERE ?- s;
== 8d9c0710c77f2972
SELECT s FROM LINE_TBL WHERE ?| s;
== 42a33471c0d2d74c
SELECT s, @-@ s FROM LSEG_TBL;
== 92a12b43af45f7b3
SELECT schemaname, sequencename, start_value, min_value, max_value, increment_by, cycle, cache_size, last_value
FROM pg_sequences
WHERE sequencename ~ ANY(ARRAY['sequence_test', 'serialtest'])
  ORDER BY sequencename ASC;
== 2e528d44d1dcbadc
SELECT sequence_name FROM information_schema.sequences WHERE sequence_name LIKE 'itest%';
== 3b16dba495951f80
SELECT session_user = current_role as c_r_ok, session_user = current_user as c_u_ok, current_setting('role') as role;
== 0ef4981599a74655
SELECT session_user, current_role, current_user, current_setting('role') as role;
== e362e14ff27ad02a
SELECT set('t');
== 29c9ec892d8126ab
SELECT strip('base hidden rebel spaceship strike'::tsvector);
== f7079e7c769cecad
SELECT sum(c) FROM (
  SELECT (SELECT count(*) FROM tenk1 t1
          INNER JOIN tenk1 t2
          ON t1.unique1 = t2.hundred + (t0.p <-> point '(0,0)')::int
          WHERE t1.twenty = (t0.p <-> point '(0,0)')::int) AS c
  FROM (VALUES (point '(0,0)'), (point '(1,0)')) t0(p)) s;
== 2702d9afcbd26f4e
SELECT sum(orbit) IGNORE NULLS FROM planets;
== f5f678ed320c2fd9
SELECT sum(unique1) over
	(order by unique1
	 rows (SELECT unique1 FROM tenk1 ORDER BY unique1 LIMIT 1) + 1 PRECEDING),
	unique1
FROM tenk1 WHERE unique1 < 10;
== 9d7bb54e34bac7a2
SELECT sum(unique1) over (order by four groups between 0 preceding and 0 following),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== 045b35ff0265f506
SELECT sum(unique1) over (order by four range between 2::int8 preceding and 1::int2 preceding exclude ties),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== 1a4a7d2c744decaf
SELECT sum(unique1) over (order by four range between 2::int8 preceding and 1::int2 preceding),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== d8572c3bb769a0f6
SELECT sum(unique1) over (order by four range between 2::int8 preceding and 6::int2 following exclude ties),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== 754f19e17764ce96
SELECT sum(unique1) over (rows between 1 following and 3 following),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== 39e631997cb0596b
SELECT sum(unique1) over (rows between 2 preceding and 2 following exclude current row),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== e7bf174c10c04258
SELECT sum(unique1) over (rows between 2 preceding and 2 following exclude group),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== ac602d14fdd1ecbf
SELECT sum(unique1) over (rows between 2 preceding and 2 following exclude no others),
	unique1, four
FROM tenk1 WHERE unique1 < 10;
== f5fc8c8b3704c85c
SELECT sum(unique1) over (rows between unbounded(1) preceding and unbounded(1) following),
       unique1, four
FROM tenk1 WHERE unique1 < 10;
== 06dbdd3ce8fa0074
SELECT sum(unique1) over (rows between unbounded.x preceding and unbounded.x following),
       unique1, four
FROM tenk1, (values (1)) as unbounded(x) WHERE unique1 < 10;
== e045d6c9f791391d
SELECT sum(unique1) over (w range between unbounded preceding and current row exclude ties),
	unique1, four
FROM tenk1 WHERE unique1 < 10 WINDOW w AS (order by four);
== ef2172bb3e935b1b
SELECT t.ctid is not null as matched, t.*, s.* FROM source s FULL OUTER JOIN target t ON s.sid = t.tid ORDER BY t.tid, s.sid;
== b59bf0941d0ea852
SELECT t1.a, t1.c, t2.a, t2.c FROM plt1_adv t1 FULL JOIN plt2_adv t2 ON (t1.a = t2.a AND t1.c = t2.c) WHERE coalesce(t1.b, 0) < 10 AND coalesce(t2.b, 0) < 10 ORDER BY t1.a, t2.a;
== 8367411eb6bc150d
SELECT t1.a, t1.c, t2.b, t2.c, t3.a + t3.b, t3.c FROM (prt1 t1 LEFT JOIN prt2 t2 ON t1.a = t2.b) RIGHT JOIN prt1_e t3 ON (t1.a = (t3.a + t3.b)/2) WHERE t3.c = 0 ORDER BY t1.a, t2.b, t3.a + t3.b;
== 2854e2ec12ba0ea0
SELECT t1.a, t2.b FROM prt1 t1, prt2 t2 WHERE t1::text = t2::text AND t1.a = t2.b ORDER BY t1.a;
== 21957ce443eb7cb4
SELECT t1.b, t1.c, t2.a, t2.c, t3.a, t3.c FROM prt2_adv t1 LEFT JOIN prt1_adv t2 ON (t1.b = t2.a) INNER JOIN prt1_adv t3 ON (t1.b = t3.a) WHERE t1.a = 0 ORDER BY t1.b, t2.a, t3.a;
== 1481216858c87171
SELECT t1.oid, t1.typname
FROM pg_type as t1
WHERE t1.typtype not in ('p') AND t1.typname NOT LIKE E'\\_%'
    AND NOT EXISTS
    (SELECT 1 FROM pg_type as t2
     WHERE t2.typname = ('_' || t1.typname)::name AND
           t2.typelem = t1.oid and t1.typarray = t2.oid)
ORDER BY t1.oid;
== 23a48b6da5e8226d
SELECT table_name, is_insertable_into
  FROM information_schema.tables
 WHERE table_name = 'rw_view1';
== 2e526df225c7603c
SELECT text 'text' || char(20) ' and characters' AS "Concat text to char";
== 7b40a1f8229cca25
SELECT text 'text' || varchar ' and varchar' AS "Concat text to varchar";
== 097b82f31f5e7d65
SELECT time '11:27:42' + interval 'infinity';
== 351702e3d32bab8a
SELECT time with time zone 'T04+08';
== 5fcfa4c64f522345
SELECT timestamp 'infinity' = timestamp '+infinity' AS t;
== 2db92a2cad746d4b
SELECT to_timestamp('0097/Feb/16 --> 08:14:30', 'YYYY/Mon/DD --> HH:MI:SS');
== 41e52578ed431054
SELECT trim(leading E'\\000'::bytea from E'\\000Tom\\000'::bytea);
== dda2d3a5b1aed178
SELECT trim(trailing E'\\000'::bytea from E'\\000Tom\\000'::bytea);
== f21d5f3decff29fa
SELECT true::boolean::text AS true, false::boolean::text AS false;
== f5c82694f6b008f4
SELECT true<>-1 BETWEEN 1 AND 1;
== 8e8ad7d33c1b934d
SELECT ts_rank_cd(strip(to_tsvector('both stripped')),
                  to_tsquery('both & stripped'));
== 79d9587eba7499ee
SELECT ts_rank_cd(to_tsvector('unstripped') || strip(to_tsvector('stripped')),
                  to_tsquery('unstripped & stripped'));
== 2a59fdb1d92148ba
SELECT u.uid, u.name FROM node n
INNER JOIN users u ON u.uid = n.uid
WHERE n.type = 'blog' AND n.status = 1
GROUP BY u.uid;
== 1029b8636fb72b1f
SELECT unique1, unique2 FROM onek_with_null
  ORDER BY unique2 DESC LIMIT 5;
== b56e38a2ebaa42fb
SELECT v = v::bytea::uuid as matched FROM gen_random_uuid() v;
== 1d255fe1b4e00254
SELECT v as value, hash_array(v)::bit(32) as standard
FROM   (VALUES ('{101}'::varbit[])) x(v);
== 85cb95c749902322
SELECT v, EXTRACT(year FROM d), count(*)
 FROM ctv_data
 GROUP BY 1, 2
 ORDER BY 1, 2;
== 654108093657bee4
SELECT x FROM test3ci WHERE x ILIKE 'a%';
== 6e01220c1243b86c
SELECT x FROM test3ci WHERE x SIMILAR TO 'a%';
== 8dd8f6257a71f4bc
SELECT x IS NULL AS is_null,
       json_exists(x, 'strict $.a') AS je
FROM (VALUES ('1'::jsonb), (NULL), ('1'::jsonb)) v(x);
== 1bea42141defb1bb
SELECT x IS NULL AS is_null,
       json_query(x, '$.a' DEFAULT '"empty"' ON EMPTY) AS jq
FROM (VALUES ('{}'::jsonb), (NULL), ('{}'::jsonb)) v(x);
== 60983e8fe8875504
SELECT x,
       nth_value(x,2) IGNORE NULLS OVER w
FROM generate_series(1,5) g(x)
WINDOW w AS (ORDER BY x ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING);
== fb2431bdb6d048aa
SELECT x, count(*) FROM test3ci GROUP BY x HAVING (CASE x WHEN ('{abc}'::text[]::nonempty_text[])[1] THEN true ELSE false END);
== 810bf4f30cd98cf2
SELECT x, count(*) FROM test3ci GROUP BY x HAVING ROW(x, 1) < ROW('ABC' COLLATE case_sensitive, 1) ORDER BY 1;
== f27957b4d85d8092
SELECT xml '<?xml version="1.0"?> <!-- hi--> <!DOCTYPE a><a/>';
== aedb456dc5210835
SELECT xmlelement(name element, xmlelement(name nested, 'stuff'));
== 52813df93fd5500c
SELECT xmlelement(name employees, xmlagg(xmlelement(name name, name))) FROM emp;
== 793af3d3160a9046
SELECT xmlelement(name foo, xml 'bar');
== 6adc7575da62aa37
SELECT xmlexists('count(/nosuchtag)' PASSING BY REF '<root/>');
== 655d24c5a1fe0b5d
SELECT xmlforest(c1, c2, c3, c4) FROM testxmlschema.test3;
== 238201b248c8d87b
SELECT xmlparse(content '');
== 30e49cd2ee3d6fdd
SELECT xmlpi(name xml, null);
== bf67cbf8c8c97b53
SELECT xmlroot (
  xmlelement (
    name gazonk,
    xmlattributes (
      'val' AS name,
      1 + 1 AS num
    ),
    xmlelement (
      NAME qux,
      'foo'
    )
  ),
  version '1.0',
  standalone yes
);
== dee15ed69227f6c7
SELECT xmlroot(xml '<foo/>', version no value, standalone yes);
== 86df85a5972e7c59
SELECT xmlroot(xmlroot(xml '<foo/>', version '1.0'), version '1.1', standalone no);
== 270ac57190251103
SELECT xmlserialize(CONTENT  '' AS text INDENT);
== 5b2f10ca6cf10f30
SELECT xmlserialize(CONTENT  '<foo><bar><val x="y">42</val></bar></foo>' AS text) = xmlserialize(CONTENT '<foo><bar><val x="y">42</val></bar></foo>' AS text NO INDENT);
== 7d98ad4906c6388a
SELECT xmlserialize(CONTENT  NULL AS text INDENT);
== c3a0700286acf1ed
SELECT xmlserialize(DOCUMENT NULL AS text INDENT);
== 1c122f39a64d4026
SELECT xmlserialize(content data as character varying(20)) FROM xmltest;
== 7b0776c321df750d
SELECT xmltable.* FROM xmldata, LATERAL xmltable('/ROWS/ROW[COUNTRY_NAME="Japan" or COUNTRY_NAME="India"]' PASSING data COLUMNS id FOR ORDINALITY);
== e3b3f6a5dbf7dc87
SELECT xmltable.* FROM xmltest2, LATERAL xmltable('/d/r' PASSING x COLUMNS a int PATH '' || lower(_path) || 'c');
== 57548e91c42a2d6c
SELECT xmltext('x'|| '<P>73</P>'::xml || .42 || true || 'j'::char);
== 2a9526a7ba35bd0e
SELECT |@|ARRAY[1,2,3];
== 7544bed2405e0db9
SELECT ~b                       FROM macaddr_data;
== 768cf04e4871a742
SET CONSTRAINTS ALL DEFERRED;
== 1290e0157a7ded5a
SET CONSTRAINTS ALL IMMEDIATE;
== 95773ef170cd3d39
SET CONSTRAINTS fk_a_fkey DEFERRED;
== b09d9a131043ca52
SET LOCAL SESSION AUTHORIZATION regress_seq_user;
== cd1cb5db438133f6
SET LOCAL TIME ZONE -8;
== 7522644f6fda0b45
SET LOCAL TIME ZONE 10.5;
== 96b8db057a1b8afd
SET LOCAL stats_fetch_consistency = cache;
== b75faa360a1e1d52
SET LOCAL stats_fetch_consistency = snapshot;
== b3a4e8992eac5e04
SET ROLE TO regress_display_role;
== cc52585a75db4e89
SET SESSION AUTHORIZATION 'regress_publication_user';
== ab842075493b3fdc
SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY;
== 390274203bbe97d5
SET TIME ZONE '+2';
== bd23c53171846704
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ ONLY, DEFERRABLE;
== cac1a67d9fc1922c
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;
== afa0f46df19356e2
SET TRANSACTION READ WRITE;
== 42d36eda3e3eefbc
SET TRANSACTION SNAPSHOT 'FFF-FFF-F';
== 42f2877f6dde4814
SET XML OPTION CONTENT;
== 392676ed73c48e1f
SET XML OPTION DOCUMENT;
== 2dbb86aecaadc5e6
SET bytea_output TO escape;
== 5f0130ee9901960d
SET default_text_search_config=simple;
== a738da43b70a0444
SET default_transaction_isolation = serializable;
== f9a79e5fcb898aa1
SET enable_hashagg TO false;
== de8760041c88a34d
SET enable_sort TO off;
== 9a0123d0fb57981e
SET extra_float_digits TO -3;
== ef291b2fa593b088
SET row_security TO ON;
== a9d421441723ac47
SET session_replication_role = replica;
== 16b4f1640bf666b2
SET work_mem TO DEFAULT;
== 1c774ce0a97f02f3
SET xmloption TO CONTENT;
== 60690c47b7db2ac0
SET xmloption TO DOCUMENT;
== 53c47809daa68be2
SHOW TIME ZONE;
== 7f355dcf1ccd5f38
SHOW custom.my_guc;
== 61e6f1fd75984011
START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE, DEFERRABLE;
== 9c4a55167f10c083
START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE, DEFERRABLE;
== 791aca8838d8aa0f
TABLE r1;
== 71190be9ea680b2e
TRUNCATE ONLY trunc_fb, ONLY trunc_fa;
== 520d5936562a083f
TRUNCATE TABLE y;
== 3a0163ac00c61a6c
TRUNCATE truncate_a RESTART IDENTITY;
== ccba8db38e613389
UNLISTEN *;
== c6dd0753fd4b9a14
UNLISTEN notify_async2;
== dfdf46d689270f75
UPDATE ONLY b SET aa='zzz' WHERE aa='aaa';
== 6cd8432dfb5e2ee5
UPDATE alter_table_under_transition_tables
  SET name = (name::text || name::text)::integer;
== 8a45c131490123e2
UPDATE alter_table_under_transition_tables
  SET name = name || name;
== fa5a07e373e4a9be
UPDATE atest2 SET col2 = NOT col2;
== 3f0e77027c6e6d48
UPDATE clustertest SET key = 35 WHERE key = 40;
== 9490df1a76f17373
UPDATE cursor SET a = 2;
== add2d3b7d549c847
UPDATE document SET did = 8, dauthor = 'regress_rls_carol' WHERE did = 5;
== 174df0732697cdb2
UPDATE errtst_parent SET data = data + 1 WHERE partid = 0;
== 767910b109df92f6
UPDATE foo SET f2 = lower(f2), f3 = DEFAULT RETURNING foo.*, f1+f3 AS sum13;
== bd1889fe82ae4527
UPDATE foo_parted_v SET a = 1, c = c || '->P1' WHERE a = 2 AND c = 'P2'
  RETURNING 'P2:'||old.dummy, 'P1:'||new.dummy;
== 48421276b140020f
UPDATE gtest1 SET b = DEFAULT WHERE a = 1;
== e128e40b71ae3bad
UPDATE gtest26 SET a = a * -2;
== 9ede486db0bbd9e5
UPDATE hash_name_heap
   SET random = '0123456789abcdef'::name
   WHERE hash_name_heap.seqno = 6543;
== 86fbb6f81b024ea8
UPDATE hash_txt_heap
   SET random = '0123456789abcdefghijklmnop'::text
   WHERE hash_txt_heap.seqno = 4002;
== 6d563167af61c291
UPDATE indtoasttest SET cnt = cnt +1 RETURNING substring(indtoasttest::text, 1, 200);
== 06f5b6dc13d8d98e
UPDATE pg_database
SET datacl = array_fill(makeaclitem(10, 10, 'USAGE', false), ARRAY[5e5::int])
WHERE datname = 'regression_utf8';
== c5676b310b9e6e30
UPDATE point_tbl SET f1[0] = NULL WHERE f1::text = '(10,10)'::point::text RETURNING *;
== 463c2da19429ef44
UPDATE rows SET x = NULL WHERE x = 1;
== 17629aa8f013da31
UPDATE rw_view1 SET b[1] = -b[1] WHERE a = 1;
== c59a6cbc333fdb61
UPDATE target SET balance = 0 WHERE tid = 3;
== 6533d71af7fa19e3
UPDATE temporal_rng
  SET valid_at = CASE WHEN lower(valid_at) = '2018-01-01' THEN daterange('2018-01-01', '2018-01-05')
                      WHEN lower(valid_at) = '2018-02-01' THEN daterange('2018-01-05', '2018-03-01') END
  WHERE id = '[6,7)';
== 31524d751cd5b0f4
UPDATE test4nfd SET b = normalize(b, nfd);
== 91d447ab83228a11
UPDATE update_test t
  SET (a, b) = (SELECT b, a FROM update_test s WHERE s.a = t.a)
  WHERE CURRENT_USER = SESSION_USER;
== 3363a17d9e3a3dae
VACUUM (ANALYZE) vacowned;
== 8022ce436df25aac
VACUUM (ANALYZE, FULL) vactst;
== 832a1c17307bc8ff
VACUUM (FREEZE, DISABLE_PAGE_SKIPPING) reloptions_test;
== 1209595bca7afdce
VACUUM (FULL, FREEZE) vactst;
== 715731a49f2b38d3
VACUUM (INDEX_CLEANUP FALSE, FREEZE TRUE) vaccluster;
== e9e21ba513e190a7
VACUUM (PARALLEL -1) pvactst;
== e1ff44a50fef8ed2
VACUUM (PARALLEL 0, FULL TRUE) tmp;
== 1a8f3f83cbafdb82
VACUUM (PARALLEL 1, FULL FALSE) tmp;
== f552e90bf19c375b
VACUUM (PROCESS_TOAST TRUE) vac_option_tab;
== a6d3957409b0c445
VACUUM (TRUNCATE FALSE, FULL TRUE) vac_truncate_test;
== 26c30d2ed54e4455
VACUUM FREEZE indtoasttest;
== baf46a74bd69d819
VACUUM FULL t;
== 8d5473e42a40e92d
VACUUM ONLY vacparted;
== da776cf9ee73528c
VACUUM vactst;
== 438e575473f05637
VACUUM;
== f5219357b4bcc1cb
VALUES (1,2), (3,4+4), (7,77.7)
UNION ALL
SELECT 2+2, 57
UNION ALL
TABLE int8_tbl;
== 5d29d3ddf3acb5e4
VALUES (CAST('1978-07-07 19:38 America/New_York' AS TIMESTAMP WITH TIME ZONE) AT LOCAL);
== c5aa083884b1edc6
VALUES (TIMESTAMP '1978-07-07 19:38' AT LOCAL);
== aac5c5582c4a30f1
WITH
   x AS (SELECT proname, proowner, procost::numeric, pronargs,
                array_to_string(proargnames,',') as proargnames,
                case when proargtypes <> '' then array_to_string(proargtypes::oid[],',') end as proargtypes
           FROM pg_proc),
   y AS (SELECT xmlelement(name data,
                           xmlagg(xmlelement(name proc,
                                             xmlforest(proname, proowner, procost,
                                                       pronargs, proargnames, proargtypes)))) as doc
           FROM x),
   z AS (SELECT xmltable.*
           FROM y,
                LATERAL xmltable('/data/proc' PASSING doc
                                 COLUMNS proname name,
                                         proowner oid,
                                         procost float,
                                         pronargs int,
                                         proargnames text,
                                         proargtypes text))
   SELECT * FROM z
   EXCEPT SELECT * FROM x;
== 34a2f48bc08e4033
WITH RECURSIVE subdepartment(level, id, parent_department, name) AS
(
	-- non recursive term
	SELECT 1, * FROM department WHERE name = 'A'

	UNION ALL

	-- recursive term
	SELECT sd.level + 1, d.* FROM department AS d, subdepartment AS sd
		WHERE d.parent_department = sd.id
)
SELECT * FROM subdepartment WHERE level >= 2 ORDER BY name;
== 6cb0ba19cd1535df
WITH RECURSIVE t(id, path) AS (
    VALUES(1,ARRAY[]::integer[])
UNION ALL
    SELECT tree.id, t.path || tree.id
    FROM tree JOIN t ON (tree.parent_id = t.id)
)
SELECT t1.*, t2.* FROM t AS t1 JOIN t AS t2 ON
	(t1.path[1] = t2.path[1] AND
	array_upper(t1.path,1) = 1 AND
	array_upper(t2.path,1) > 1)
	ORDER BY t1.id, t2.id;
== 1d9fcdf1df947847
WITH RECURSIVE x(n) AS (SELECT 1 INTERSECT SELECT n+1 FROM x)
	SELECT * FROM x;
== 82133dcf060d4ac7
WITH cte1 AS MATERIALIZED (SELECT * FROM t1 WHERE f_leak(b)) SELECT * FROM cte1;
== 6b0ea08b6439ab61
WITH m AS (
    MERGE INTO sq_target t
    USING sq_source s
    ON tid = sid
    WHEN MATCHED AND tid >= 2 THEN
        UPDATE SET balance = t.balance + delta
    WHEN NOT MATCHED THEN
        INSERT (balance, tid) VALUES (balance + delta, sid)
    WHEN MATCHED AND tid < 2 THEN
        DELETE
    RETURNING merge_action() AS action, old AS old_data, new AS new_data, t.*,
              CASE merge_action()
                  WHEN 'INSERT' THEN 'Inserted '||t
                  WHEN 'UPDATE' THEN 'Added '||delta||' to balance'
                  WHEN 'DELETE' THEN 'Removed '||t
              END AS description
), m2 AS (
    MERGE INTO sq_target_merge_log l
    USING m
    ON l.tid = m.tid
    WHEN MATCHED THEN
        UPDATE SET last_change = description
    WHEN NOT MATCHED THEN
        INSERT VALUES (m.tid, description)
    RETURNING m.*, merge_action() AS log_action, old AS old_log, new AS new_log, l.*
)
SELECT * FROM m2;
== c61ff50882f196e3
WITH rows AS
  (SELECT ctid, lag(a) OVER (ORDER BY ctid) AS la, a FROM clstr_expression)
SELECT * FROM rows WHERE la < a;
== 8e4e04ae2001ca2c
WITH rows AS
  (SELECT i, to_char(i, 'RN') AS roman FROM generate_series(1, 3999) AS i)
SELECT
  bool_and(to_number(roman, 'RN') = i) as valid
FROM rows;
== 95f23737872b8127
WITH t(x, bc_result) AS (VALUES
('9.0e-1', -1.0000000000000000),
('6.0e-1', -.3979400086720376),
('3.0e-1', -.1549019599857432),
('9.0e-8', -.000000039086505130185422),
('6.0e-8', -.000000026057669695925208),
('3.0e-8', -.000000013028834652530076),
('9.0e-15', -.0000000000000039086503371292840),
('6.0e-15', -.0000000000000026057668914195188),
('3.0e-15', -.0000000000000013028834457097574),
('9.0e-22', -.00000000000000000000039086503371292664),
('6.0e-22', -.00000000000000000000026057668914195110),
('3.0e-22', -.00000000000000000000013028834457097555),
('9.0e-29', -.000000000000000000000000000039086503371292664),
('6.0e-29', -.000000000000000000000000000026057668914195110),
('3.0e-29', -.000000000000000000000000000013028834457097555),
('9.0e-36', -.0000000000000000000000000000000000039086503371292664),
('6.0e-36', -.0000000000000000000000000000000000026057668914195110),
('3.0e-36', -.0000000000000000000000000000000000013028834457097555))
SELECT '1-'||x, bc_result, log(1.0-x::numeric), log(1.0-x::numeric)-bc_result AS diff FROM t;
== 23df60f1e8b2d640
WITH t(x, bc_result) AS (VALUES
('9.0e-1', .2787536009528290),
('6.0e-1', .2041199826559248),
('3.0e-1', .1139433523068368),
('9.0e-8', .000000039086501612400118),
('6.0e-8', .000000026057668132465074),
('3.0e-8', .000000013028834261665042),
('9.0e-15', .0000000000000039086503371292489),
('6.0e-15', .0000000000000026057668914195031),
('3.0e-15', .0000000000000013028834457097535),
('9.0e-22', .00000000000000000000039086503371292664),
('6.0e-22', .00000000000000000000026057668914195110),
('3.0e-22', .00000000000000000000013028834457097555),
('9.0e-29', .000000000000000000000000000039086503371292664),
('6.0e-29', .000000000000000000000000000026057668914195110),
('3.0e-29', .000000000000000000000000000013028834457097555),
('9.0e-36', .0000000000000000000000000000000000039086503371292664),
('6.0e-36', .0000000000000000000000000000000000026057668914195110),
('3.0e-36', .0000000000000000000000000000000000013028834457097555))
SELECT '1+'||x, bc_result, log(1.0+x::numeric), log(1.0+x::numeric)-bc_result AS diff FROM t;
== 54f593656d719200
alter aggregate my_rank(VARIADIC "any" ORDER BY VARIADIC "any")
  rename to test_rank;
== e721ea74ab85cb0d
alter domain con drop constraint if exists nonexistent;
== cdb84462e169ac08
alter domain dcomptypea add constraint c1 check (value[1].r <= value[1].i);
== 7d918cc06260736b
alter domain dcomptypea add constraint c2 check (value[1].r > value[1].i);
== ad9d986a5ab7041c
alter domain ddef1 drop default;
== d3adc0b42b97e294
alter event trigger regress_event_trigger enable;
== 23361c792b8581bf
alter function myfunc(int) reset all;
== 878a922b63ae1e81
alter function non_strict(text) returns null on null input;
== eddfe4fa289e4874
alter function whoami() owner to regress_fn_owner;
== 4cdccfd5f5203143
alter function whoami() security definer;
== 52ab154347fbc592
alter function whoami() security invoker;
== 101bd64e6fae2e1d
alter operator alter1.=(alter1.ctype, alter1.ctype) set schema alter2;
== 2f97e1c97a9723b7
alter operator family fam using btree add operator 3 =#=(integer,bigint);
== d1d9666d597981ee
alter operator family fam using btree drop operator 3(integer,bigint);
== c967dba6ba311941
alter table anothertab alter column atcol1 type boolean
        using case when atcol1 % 2 = 0 then true else false end;
== cda4b2cfca388509
alter table at_partitioned alter column b type numeric using b::numeric;
== 78ee958eb09e9f5e
alter table atacc1 SET WITHOUT OIDS;
== 5ad8e68338cb9722
alter table atacc1 add column test2 int default 0 primary key;
== 79aa183117dfe63f
alter table atacc1 alter column test type integer using 0;
== 19b55696f3c40eea
alter table atacc1 drop column value;
== 5802e642fe3bcb43
alter table attbl replica identity using index pk_attbl;
== ddadeb8e51e5f09a
alter table cnn_uq add unique using index cnn_uq_idx;
== 89b655d078d8ac53
alter table foo alter f1 TYPE varchar(10);
== dec046c85de7ecff
alter table gtest32 alter column e type bigint using b;
== ee0241778d38c8c9
alter table idxpart add exclude USING GIST (a with -|-);
== 79639b35c6ad03c8
alter table inh_nn4 inherit inh_nn2, inherit inh_nn1, inherit inh_nn3;
== b0c018773080bcd6
alter table p1_c1 add constraint inh_check_constraint9 check (f1 < 10) not valid enforced;
== 63ff0de0603b01bd
alter table p2 add check (f2>0);
== 017d0697ce53eb9e
alter table parent disable trigger all;
== 5b2da1552b6bbbe4
alter table parent disable trigger tg;
== df43824bfdaa97ef
alter table parent disable trigger user;
== a7a4459c328c0f8e
alter table parent enable always trigger tg;
== a641af65a20e2371
alter table parted_ch alter constraint cc enforced;
== 684dda0ff2262bb7
alter table renameColumn add column y int check (x > 0) not enforced enforced;
== 8bdcb5e2479601fd
alter table rewriteme alter column bar type timestamp;
== 097c3ae4ee46d13b
alter table simple set (parallel_workers = 2);
== 57163c54e2e432ca
alter table target alter column tid drop not null;
== 776b602d06b951e9
alter table target drop CONSTRAINT target_pkey;
== 0df20e564dd54d00
alter table test_storage alter a set storage default;
== b8ee1697fadc59e5
alter table tt3 rename c to d;
== cf06f217378d74c4
alter trigger b on middle rename to c;
== 84a7930d8bb72331
alter type insenum add value 'i1' before 'L2';
== 786f48369f55aa23
analyze rows;
== 16c147650b680062
analyze simple;
== 58a4b7cb10bbc865
begin transaction isolation level read committed;
== f12092bd1109711e
begin work;
== ecea9da4806760ed
comment on event trigger regress_event_trigger is 'test comment';
== ed04ed184b875007
copy (select t from test1 where id = 1) to stdout csv header force quote t;
== 4416a591742060f9
copy (select t into temp test3 from test1 where id=3) to stdout;
== 0a5ced0fb44d1199
copy (update copydml_test set t = 'f') to stdout;
== 7ace321ca895bb28
copy copytest to stdout json;
== 16117d3071718959
copy copytest3 from stdin csv header;
== 3f7c25882c3c59ae
copy donothingbrtrig_test from stdout;
== 71239f8a081fc184
copy header_copytest from stdin with (header wrong_choice);
== 432f134e1511c97c
copy header_copytest to stdout with (header match);
== b8963bec33fa05c4
create cast (int4 as myint) without function;
== b3e718ad90bba03a
create cast (integer as date) with function sql_to_date(integer) as assignment;
== b404398af054caaf
create constraint trigger parted_trig after insert on parted_constr_ancestor
  deferrable
  for each row execute procedure trigger_notice_ab();
== f5cb538547c20c14
create constraint trigger parted_trig_two after insert on parted_constr
  deferrable initially deferred enforced
  for each row when (bark(new.b) AND new.a % 2 = 1)
  execute procedure trigger_notice_ab();
== 855fa53743e4968b
create domain d_fail as int4 constraint cc check (values > 1) deferrable;
== cc50eab99add2722
create domain d_fail as int4 not null default 3 default 3;
== 6b89c8cac6dfec68
create domain d_fail as int4 unique;
== efd2b8c51a303b73
create domain dcheck   varchar(15) NOT NULL CHECK (VALUE = 'a' OR VALUE = 'c' OR VALUE = 'd');
== 5a8fcb7bef9338f0
create domain insert_nnarray as int[]
  check (value[1] is not null and value[2] is not null);
== 8002c332f1d1e237
create domain insert_pos_ints as int[] check (value[1] > 0);
== d97f27c7907ec0bd
create domain mynums as numeric(4,2)[1];
== c755502225aa8cd7
create domain orderedarray as int[2]
  constraint sorted check (value[1] < value[2]);
== 9e5727db219374a1
create domain posint2 as posint check (value % 2 = 0);
== 14902e351e1693a5
create domain vc4 as varchar(4);
== dc06b1796049b840
create domain weirdfloat float8 check((1 / value) < 10);
== c6608eee1012a1d8
create function anyctest(anycompatible, anycompatible)
returns anycompatible as $$
  select greatest($1, $2)
$$ language sql;
== 61629fdeee6ab64a
create function at_tab1_eq(at_tab1, at_tab1)
returns bool immutable
language sql as $$ select true $$;
== 3a6cf33807ab3559
create function atref_func(p attbl) returns text immutable
  language sql AS $$select p::text;$$;
== bac760a1dcf43cd3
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
== 38e4c87dc55df762
create function count_tt1_v() returns int8 as
'select count(*) from tt1' language sql volatile;
== ec3300d9ca585e68
create function dfunc(a varchar = 'def a', out _a varchar, c numeric = NULL, out _c numeric)
returns record as $$
  select $1, $2;
$$ language sql;
== a8fb1bfc190e14df
create function exc_using(int, text) returns int as $$
declare i int;
begin
  for i in execute 'select * from generate_series(1,$1)' using $1+1 loop
    raise notice '%', i;
  end loop;
  execute 'select $2 + $2*3 + length($1)' into i using $2,$1;
  return i;
end
$$ language plpgsql;
== 35b38c7ad87474d5
create function excpt_test3() returns void as $$
begin
    begin
        raise exception 'user exception';
    exception when others then
	    raise notice 'caught exception % %', sqlstate, sqlerrm;
	    begin
	        raise notice '% %', sqlstate, sqlerrm;
	        perform 10/0;
        exception
            when substring_error then
                -- this exception handler shouldn't be invoked
                raise notice 'unexpected exception: % %', sqlstate, sqlerrm;
	        when division_by_zero then
	            raise notice 'caught exception % %', sqlstate, sqlerrm;
	    end;
	    raise notice '% %', sqlstate, sqlerrm;
    end;
end; $$ language plpgsql;
== e4065122c2f2c51a
create function excpt_test4() returns text as $$
begin
	begin perform 1/0;
	exception when others then return sqlerrm; end;
end; $$ language plpgsql;
== adf970176ebc7615
create function execute_text_query_heap(query_sql text)
returns setof text
language plpgsql
as
$$
begin
  set enable_seqscan = on;
  set enable_bitmapscan = off;
  return query execute query_sql;
end;
$$;
== ab8add4991189809
create function expensivefunc(int) returns int
language plpgsql immutable strict cost 10000
as $$begin return $1; end$$;
== 0ccdbdce333f51f0
create function explain_filter(text) returns setof text
language plpgsql as
$$
declare
    ln text;
begin
    for ln in execute $1
    loop
        -- Replace any numeric word with just 'N'
        ln := regexp_replace(ln, '-?\m\d+\M', 'N', 'g');
        -- In sort output, the above won't match units-suffixed numbers
        ln := regexp_replace(ln, '\m\d+kB', 'NkB', 'g');
        -- Ignore text-mode buffers output because it varies depending
        -- on the system state
        CONTINUE WHEN (ln ~ ' +Buffers: .*');
        -- Ignore text-mode "Planning:" line because whether it's output
        -- varies depending on the system state
        CONTINUE WHEN (ln = 'Planning:');
        return next ln;
    end loop;
end;
$$;
== 2d3f27569101e71f
create function explain_filter_to_json(text) returns jsonb
language plpgsql as
$$
declare
    data text := '';
    ln text;
begin
    for ln in execute $1
    loop
        -- Replace any numeric word with just '0'
        ln := regexp_replace(ln, '\m\d+\M', '0', 'g');
        data := data || ln;
    end loop;
    return data::jsonb;
end;
$$;
== 5180c775d8cdbbc0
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
== 282391fafcbe39fb
create function f1(in i int, out j int) returns setof int as $$
begin
  j := i+1;
  return next;
  j := i+2;
  return next;
  return;
end$$ language plpgsql;
== 3c0a74ffed5a8b2d
create function f1(x anyelement) returns anyarray as $$
begin
  return array[x + 1, x + 2];
end$$ language plpgsql;
== a1f93723d3a5d356
create function fipshash(bytea)
    returns text
    strict immutable parallel safe leakproof
    return substr(encode(sha256($1), 'hex'), 1, 32);
== 0a8bfa56c74d1342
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
== b62fae98f4bb4967
create function hashint8alias1(int8alias1) returns int
  strict immutable language internal as 'hashint8';
== 3ec7781f431d2ce5
create function inverse(int) returns float8 as
$$
begin
  analyze revalidate_bug;
  return 1::float8/$1;
exception
  when division_by_zero then return 0;
end$$ language plpgsql volatile;
== c5a92f04983634fb
create function longname(fullname) returns text language sql
as $$select $1.first || ' ' || $1.last$$;
== 38e5d2293037430c
create function myinthash(myint) returns integer strict immutable language
  internal as 'hashint4';
== 0aaee3c73b18a876
create function myintne(myint, myint) returns bool as $$
begin
  return not myinteq($1, $2);
end;
$$ language plpgsql immutable;
== 283c03a86ad67f17
create function non_strict(text) returns text as
    'select coalesce($1, ''got passed a null'');'
    language sql called on null input;
== e5917001ae07c3c6
create function notice_after_tab_progress_reporting() returns trigger AS
$$
declare report record;
begin
  -- The fields ignored here are the ones that may not remain
  -- consistent across multiple runs.  The sizes reported may differ
  -- across platforms, so just check if these are strictly positive.
  with progress_data as (
    select
       relid::regclass::text as relname,
       command,
       type,
       bytes_processed > 0 as has_bytes_processed,
       bytes_total > 0 as has_bytes_total,
       tuples_processed,
       tuples_excluded,
       tuples_skipped
      from pg_stat_progress_copy
      where pid = pg_backend_pid())
  select into report (to_jsonb(r)) as value
    from progress_data r;

  raise info 'progress: %', report.value::text;
  return new;
end;
$$ language plpgsql;
== 5efa212ab593b8bf
create function parallel_safe_volatile(a int) returns int as
  $$ begin return a; end; $$ parallel safe volatile language plpgsql;
== 3c14dc0802a3daea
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
== 564b24bfa8e0d731
create function pg_temp.whoami() returns text
  as $$select 'temp'::text$$ language sql;
== d820ef11d41ed589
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
== 9b00d3e4bed6da99
create function ret_query1(out int, out int) returns setof record as $$
begin
    $1 := -1;
    $2 := -2;
    return next;
    return query select x + 1, x * 10 from generate_series(0, 10) s (x);
    return next;
end;
$$ language plpgsql;
== 0d88b9e3514b7309
create function sc_test() returns setof integer as $$
declare
  c scroll cursor for select f1 from int4_tbl;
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
== a40ebb846ae8a564
create function set_role_and_error(int) returns int as
  $$ select 1 / $1 $$ language sql parallel safe
  set role = regress_parallel_worker;
== 3f3fec3261892690
create function sp_add_user(a_login text) returns int as $$
declare my_id_user int;
begin
  my_id_user = sp_id_user( a_login );
  IF  my_id_user > 0 THEN
    RETURN -1;  -- error code for existing user
  END IF;
  INSERT INTO users ( login ) VALUES ( a_login );
  my_id_user = sp_id_user( a_login );
  IF  my_id_user = 0 THEN
    RETURN -2;  -- error code for insertion failure
  END IF;
  RETURN my_id_user;
end$$ language plpgsql;
== 4a156bedb0dcc4ba
create function sp_test_func() returns setof text as
$$ select 'foo'::varchar union all select 'bar'::varchar $$
language sql stable;
== 225cda1e7f6511d5
create function sql_if(bool, anyelement, anyelement) returns anyelement as $$
select case when $1 then $2 else $3 end $$ language sql;
== 729e8ff0fdfef155
create function test_strict(text) returns text as
    'select coalesce($1, ''got passed a null'');'
    language sql returns null on null input;
== 568cca73483dbce8
create function tg_iface_biu() returns trigger as $$
declare
    sname	text;
    sysrec	record;
begin
    select into sysrec * from system where name = new.sysname;
    if not found then
        raise exception $q$system "%" does not exist$q$, new.sysname;
    end if;
    sname := 'IF.' || new.sysname;
    sname := sname || '.';
    sname := sname || new.ifname;
    if length(sname) > 20 then
        raise exception 'IFace slotname "%" too long (20 char max)', sname;
    end if;
    new.slotname := sname;
    return new;
end;
$$ language plpgsql;
== e29eab1cdafafd31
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
== 42392d64773cb4fc
create function unreserved_test() returns int as $$
declare
  forward int := 21;
begin
  forward := forward * 2;
  return forward;
end
$$ language plpgsql;
== d4a73bb5717b0c9e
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
== 21a2117de794faa8
create function xfloat4in(cstring) returns xfloat4 immutable strict
  language internal as 'int4in';
== dcd5af8f9122ca80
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
== 34fbce1e29ffa5a5
create index concurrently on idxpart (a);
== 1f4e325b28a01450
create index on only idxpart (a);
== 67b5af245f44ebcc
create index on permtest_parent (left(c, 3));
== 7c62235288248b4f
create operator =#= (leftarg=integer, rightarg=bigint, function=int48eq);
== 09d12e2d99d9539f
create operator class int_ops for type integer using btree family fam as
  operator 1 <(integer,integer), operator 2 <=(integer,integer),
  operator 3 =(integer,integer), operator 4 >=(integer,integer),
  operator 5 >(integer,integer), function 1 btint4cmp(integer,integer);
== f4a39773ed40f68c
create operator pg_temp.@@ (leftarg = int4, rightarg = int4, procedure = int4mi);
== 02aafea902bcd2a4
create operator ||
  (function = xmlconcat2, leftarg=xml, rightarg=xml);
== e869d0685f19eb11
create or replace function array_elem_check(numeric) returns numeric as $$
declare
  x mynums;
begin
  x[1] := $1;
  return x[1];
end$$ language plpgsql;
== 58dc8787631c07df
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
== 55788e82cb334e13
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
== d0daea56de1df981
create or replace function dfunc(a variadic int[] default array[]::int[]) returns int as
$$ select array_upper($1, 1) $$ language sql;
== a46d5eaf3e32bbb9
create or replace function exc_using(int) returns void as $$
declare
  c refcursor;
  i int;
begin
  open c for execute 'select * from generate_series(1,$1)' using $1+1;
  loop
    fetch c into i;
    exit when not found;
    raise notice '%', i;
  end loop;
  close c;
  return;
end;
$$ language plpgsql;
== 765d831fd00ee6a9
create or replace function explain_analyze_inc_sort_nodes(query text)
returns jsonb language plpgsql
as
$$
declare
  elements jsonb;
  element jsonb;
  matching_nodes jsonb := '[]'::jsonb;
begin
  execute 'explain (analyze, costs off, summary off, timing off, buffers off, format ''json'') ' || query into strict elements;
  while jsonb_array_length(elements) > 0 loop
    element := elements->0;
    elements := elements - 0;
    case jsonb_typeof(element)
    when 'array' then
      if jsonb_array_length(element) > 0 then
        elements := elements || element;
      end if;
    when 'object' then
      if element ? 'Plan' then
        elements := elements || jsonb_build_array(element->'Plan');
        element := element - 'Plan';
      else
        if element ? 'Plans' then
          elements := elements || jsonb_build_array(element->'Plans');
          element := element - 'Plans';
        end if;
        if (element->>'Node Type')::text = 'Incremental Sort' then
          matching_nodes := matching_nodes || element;
        end if;
      end if;
    end case;
  end loop;
  return matching_nodes;
end;
$$;
== ff0b68b2ceaf7e9a
create or replace function explain_analyze_inc_sort_nodes_verify_invariants(query text)
returns bool language plpgsql
as
$$
declare
  node jsonb;
  group_stats jsonb;
  group_key text;
  space_key text;
begin
  for node in select * from jsonb_array_elements(explain_analyze_inc_sort_nodes(query)) t loop
    for group_key in select unnest(array['Full-sort Groups', 'Pre-sorted Groups']::text[]) t loop
      group_stats := node->group_key;
      for space_key in select unnest(array['Sort Space Memory', 'Sort Space Disk']::text[]) t loop
        if (group_stats->space_key->'Peak Sort Space Used')::bigint < (group_stats->space_key->'Peak Sort Space Used')::bigint then
          raise exception '% has invalid max space < average space', group_key;
        end if;
      end loop;
    end loop;
  end loop;
  return true;
end;
$$;
== 550a1da4a6e227d5
create or replace function f1(inout i int) as $$
begin
  i := i+1;
end$$ language plpgsql;
== dc913881cd57a9a3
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
== 8d31ad97020b25fd
create or replace function max_xacttest() returns smallint language sql as
'select max(a) from xacttest' stable;
== 345e509e6517bdd6
create or replace function merge_trigfunc () returns trigger
language plpgsql as
$$
DECLARE
	line text;
BEGIN
	SELECT INTO line format('%s %s %s trigger%s',
		TG_WHEN, TG_OP, TG_LEVEL, CASE
		WHEN TG_OP = 'INSERT' AND TG_LEVEL = 'ROW'
			THEN format(' row: %s', NEW)
		WHEN TG_OP = 'UPDATE' AND TG_LEVEL = 'ROW'
			THEN format(' row: %s -> %s', OLD, NEW)
		WHEN TG_OP = 'DELETE' AND TG_LEVEL = 'ROW'
			THEN format(' row: %s', OLD)
		END);

	RAISE NOTICE '%', line;
	IF (TG_WHEN = 'BEFORE' AND TG_LEVEL = 'ROW') THEN
		IF (TG_OP = 'DELETE') THEN
			RETURN OLD;
		ELSE
			RETURN NEW;
		END IF;
	ELSE
		RETURN NULL;
	END IF;
END;
$$;
== 53dd59185824c95c
create or replace function parted_trigfunc() returns trigger language plpgsql as $$
begin
  new.a = new.a + new.b;
  return new;
end;
$$;
== 672acf09752e7aea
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
== b9eb02f2bac17d79
create or replace function rls_f() returns setof rls_t
  stable language sql
  as $$ with cte as (select * from rls_t) select * from cte $$;
== cda6ebbd9e717825
create or replace function rngfuncbar(out integer, out numeric) as
$$ select (1, 2) $$ language sql;
== a298baf3f871fd86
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
== fe8dcbd46ec352f3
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
== b462e2aac1c26bfa
create or replace function sc_test() returns setof integer as $$
declare
  c refcursor;
  x integer;
begin
  open c scroll for execute 'select f1 from int4_tbl';
  fetch last from c into x;
  while found loop
    return next x;
    fetch relative -2 from c into x;
  end loop;
  close c;
end;
$$ language plpgsql;
== 7f2736117725b8e0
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
== d28639543b1857c5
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
== a054ac0f7631e900
create or replace function stacked_diagnostics_test() returns void as $$
declare _column_name text;
        _constraint_name text;
        _datatype_name text;
        _table_name text;
        _schema_name text;
begin
  raise exception using
    column = '>>some column name<<',
    constraint = '>>some constraint name<<',
    datatype = '>>some datatype name<<',
    table = '>>some table name<<',
    schema = '>>some schema name<<';
exception when others then
  get stacked diagnostics
        _column_name = column_name,
        _constraint_name = constraint_name,
        _datatype_name = pg_datatype_name,
        _table_name = table_name,
        _schema_name = schema_name;
  raise notice 'column %, constraint %, type %, table %, schema %',
    _column_name, _constraint_name, _datatype_name, _table_name, _schema_name;
end;
$$ language plpgsql;
== 2fbcc5a53e35455f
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
== 7d8e2bc4f65df1bd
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
== 9594c5f8c47fca7b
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
== 500caa104576e92f
create or replace function stricttest() returns void as $$
declare x record;
begin
  -- should work
  select * from foo where f1 = 3 into strict x;
  raise notice 'x.f1 = %, x.f2 = %', x.f1, x.f2;
end$$ language plpgsql;
== 920bf3fea8edbfd1
create or replace function test_conv(
  input IN bytea,
  src_encoding IN text,
  dst_encoding IN text,

  result OUT bytea,
  errorat OUT bytea,
  error OUT text)
language plpgsql as
$$
declare
  validlen int;
begin
  -- First try to perform the conversion with noError = false. If that errors out,
  -- capture the error message, and try again with noError = true. The second call
  -- should succeed and return the position of the error, return that too.
  begin
    select * into validlen, result from test_enc_conversion(input, src_encoding, dst_encoding, false);
    errorat = NULL;
    error := NULL;
  exception when others then
    error := sqlerrm;
    select * into validlen, result from test_enc_conversion(input, src_encoding, dst_encoding, true);
    errorat = substr(input, validlen + 1);
  end;
  return;
end;
$$;
== 42a24d1f9005e2df
create or replace function unreserved_test() returns int as $$
declare
  comment int := 21;
begin
  comment := comment * 2;
  comment on function unreserved_test() is 'this is a test';
  return comment;
end
$$ language plpgsql;
== 98e315b4112c213e
create or replace function unreserved_test() returns int as $$
declare
  return int := 42;
begin
  return := return + 1;
  return return;
end
$$ language plpgsql;
== 3276332394b693d6
create or replace rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 11 for update of old;
== 8090df427e934c1b
create or replace temp view v1 as
  select 2+2+4 as f1;
== 29163dd2c0586bd7
create or replace trigger my_trig
  before insert on my_table
  for each row execute procedure funcB();
== 338ce678467cc72b
create or replace view agg_view1 as
  select aggfns(a,b,c order by c using ~<~)
    from (values (1,3,'foo'),(0,null,null),(2,2,'bar'),(3,1,'baz')) v(a,b,c);
== 37cbe5ef3ba82f2a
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
== 1c1d51a14118db7b
create publication pub1 for table alter1.t1, tables in schema alter2;
== c9f44cea5d915aa5
create rule "_RETURN" as on select to rules_fooview do instead
  select 1 as x, 'aaa'::text as y;
== 4ab2404fcf176a3a
create rule qqq as on delete to copydml_test do instead (insert into copydml_test default values; insert into copydml_test default values);
== 23dcd653be0f1e29
create rule qqq as on delete to copydml_test where old.t <> 'f' do instead insert into copydml_test default values;
== dbceffa7c5c3e5a0
create rule qqq as on insert to copydml_test do also delete from copydml_test;
== bd0e108d18b5f3e7
create rule qqq as on insert to copydml_test where new.t <> 'f' do instead delete from copydml_test;
== e76cf796b49447fb
create rule r1 as on delete to t1 do delete from t2 where t2.b = old.a;
== c42843383f638947
create rule r2 as on update to rules_src do also
  values(old.*, 'old'), (new.*, 'new');
== 994e3295e2ba51a6
create rule r4 as on delete to rules_src do notify rules_src_deletion;
== 0c40329dd09395e6
create rule rrule as
  on update to vview do instead
(
  insert into cchild (pid, descrip)
    select old.pid, new.descrip where old.descrip isnull;
  update cchild set descrip = new.descrip where cchild.pid = old.pid;
);
== c4f3c4ac848f462a
create rule rtest_nothn_r1 as on insert to rtest_nothn1
	where new.a >= 10 and new.a < 20 do instead nothing;
== 83832c8aa4bff1b1
create rule rtest_pers_upd as on update to rtest_person do also
	update rtest_admin set pname = new.pname where pname = old.pname;
== 185721eacd34fca1
create rule rtest_sys_del as on delete to rtest_system do also (
	delete from rtest_interface where sysname = old.sysname;
	delete from rtest_admin where sysname = old.sysname;
	);
== 6565e38daee84bfd
create rule rtest_t5_ins as on insert to rtest_t5
		where new.a > 15 do
	insert into rtest_t7 values (new.a, new.b);
== 95dbb0494bcdf46b
create rule rule_and_refint_t3_ins as on insert to rule_and_refint_t3
	where (exists (select 1 from rule_and_refint_t3
			where (((rule_and_refint_t3.id3a = new.id3a)
			and (rule_and_refint_t3.id3b = new.id3b))
			and (rule_and_refint_t3.id3c = new.id3c))))
	do instead update rule_and_refint_t3 set data = new.data
	where (((rule_and_refint_t3.id3a = new.id3a)
	and (rule_and_refint_t3.id3b = new.id3b))
	and (rule_and_refint_t3.id3c = new.id3c));
== 7a85f529bc742882
create rule shipped_view_update as on update to shipped_view do instead
    update shipped set partnum = new.partnum, value = new.value
        where ttype = new.ttype and ordnum = new.ordnum;
== 5cbb8eab263b2f61
create rule t1_upd_1 as on update to t1
	where old.a >= 0 and old.a < 10
	do instead
	update t1_1 set a = new.a where a = old.a;
== b8bf1d3f396313eb
create rule v1_upd_rule as on update to v1
  do also insert into log values (new.*);
== bd775203026d000e
create schema fkpart0
  create table pkey (a int primary key)
  create table fk_part (a int) partition by list (a)
  create table fk_part_1 partition of fk_part
      (foreign key (a) references fkpart0.pkey) for values in (1)
  create table fk_part_23 partition of fk_part
      (foreign key (a) references fkpart0.pkey) for values in (2, 3)
      partition by list (a)
  create table fk_part_23_2 partition of fk_part_23 for values in (2);
== 99e77bfca59ff53e
create statistics (ndistinct) on a, b from stts_t1;
== a202f6ffcec8ce4e
create statistics on b, c from stts_t2;
== 1f48ddfb965390ba
create table Hub (
    name	char(14),
    comment	text,
    nslots	integer
);
== 4513bca8efe573bc
create table System (
    name	text,
    comment	text
);
== 12e67ba0c70a7c4b
create table child (a double precision, b decimal(10,4)) inherits (parent);
== ef914922606d946b
create table cold(k bigint references p(k));
== 5232473080c2322f
create table inh_child (f1 int not null no inherit, f2 int);
== 9fa91831a1beadc7
create table inh_lp (a int, value int);
== 6538f88619a49f69
create table inh_nn1 (f1 int check(f1 > 5) primary key references inh_nn1, f2 int not null);
== fa1786f12b4d3dfa
create table mc2pinf1 partition of mc2pinf for values from (0, 0) to (maxvalue, maxvalue);
== 516f6642535764d7
create table mc2pinf2 partition of mc2pinf for values from (minvalue, minvalue) to (0, 0);
== 6221860f3a7e6396
create table notnull_tbl1 (a int primary key constraint foo not null);
== f0da4c884b953032
create table notnull_tbl4 (a int not null constraint foo not null);
== 0f0412cfdd612bea
create table notnull_tbl_fail (a int not null no inherit primary key);
== b10b410f66c3fe60
create table notnull_tbl_fail (a serial constraint foo not null no inherit constraint foo not null);
== 654d549f24ed53ce
create table nv_parent (d date, check (false) no inherit not valid);
== bb04ab9466092997
create table p1_c2(constraint f1_pos CHECK (f1 > 0)) inherits (p1);
== 161b800b5ae50ea2
create table rtest_emplog (ename char(20), who name, action char(10), newsal numeric, oldsal numeric);
== ad0412bc700069e0
create table simple as
  select generate_series(1, 20000) AS id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
== bfcb40d03ad9c627
create table syscolconflicttest(key int4, data text);
== 5dc2888c78cd914c
create table test_storage (a text, c text storage plain);
== 67c886946556a31b
create table test_storage_failed (a text, b int storage extended);
== c05889456e72f175
create table trigtest (
  a integer,
  b bool default true not null,
  c text default 'xyzzy' not null);
== 3bf988f49c4d4b35
create temp sequence seq;
== 63ea44701b008ac0
create temp table a (
     code char not null,
     constraint a_pk primary key (code)
);
== d5864150867695ec
create temp table arr_tbl (f1 int[] unique);
== 44f662fd58aafa46
create temp table cc (f1 int references pp on update no action on delete no action);
== 9046e3c7cddb6f1c
create temp table cc (f1 int references pp on update restrict on delete restrict);
== 0493272f7416faed
create temp table copy_default (
	id integer primary key,
	text_value text not null default 'test',
	ts_value timestamp without time zone not null default '2022-07-05'
);
== f477a3f618901b8f
create temp table datetimes(
    id int,
    f_time time,
    f_timetz timetz,
    f_interval interval,
    f_timestamptz timestamptz,
    f_timestamp timestamp
);
== 31983604990fadf0
create temp table defc (f1 int default 0
                        references defp on delete set default);
== 7840231410e57929
create temp table fullname (first text, last text);
== 49158dcc48ecf149
create temp table graph( f int, t int, label text );
== 3cf16974f3401979
create temp table items (id text, owner text);
== f57b07adf1b31a90
create temp table parts (
    partnum     text,
    cost        float8
);
== e0be64ecc5c2a378
create temp table t1_1 (check (a >= 0 and a < 10)) inherits (t1);
== 0b3eef31fe33a1fe
create temp table t2 (a integer primary key, b integer references t1);
== b32025733f6b7df2
create temp table uniquetbl (f1 text unique);
== 990c0b309f5d30eb
create temp view v1 as
select f1::int from t1 left join t2 using (f1) group by f1;
== 6d2cc15303faaf2c
create temp view v_cycle1 as
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set is_cycle using path
select f, t, label from search_graph;
== 5a16d595fd0e8052
create temporary view vw_ord as select * from (values (1)) v(n) join rows from(rngfunct(1),rngfunct(2)) with ordinality as z(a,b,c,d,ord) on (n=ord);
== 70a7c5d99f6f9792
create text search configuration alter1.cfg(parser = alter1.prs);
== b4ac8aa292c66f71
create text search parser alter1.prs(start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype);
== a1e58d228f14038b
create trigger failed instead of update on parted_trig
  for each row execute procedure trigger_nothing();
== caa35fa2bd911875
create trigger t before insert or update on parted
  for each row execute function parted_trigfunc();
== a55b3450c9065f06
create trigger tg_hub_a after insert or update or delete
    on Hub for each row execute procedure tg_hub_a();
== e408414acec4191b
create trigger tg_stmt after insert on parent
  for statement execute procedure trig_nothing();
== d81b6c2d330f9d28
create trigger tg_system_au after update
    on System for each row execute procedure tg_system_au();
== 58cb6e35efea0386
create trigger ttdummy
	before delete or update on alterlock
	for each row
	execute procedure
	ttdummy (1, 1);
== 5463ca83057df493
create trigger xtrig
  after update on bar1
  referencing old table as old
  for each statement execute procedure xtrig();
== 4a1506a3744252c8
create type myint (input = myintin, output = myintout, like = int4);
== 7e495fe04e3dfbd8
create type textrange1 as range(subtype=text, collation="C");
== bd6d7c1a1805158e
create unique index System_name on System using btree (name text_ops);
== 20d62caa06b276e1
create unique index part_comp_key_index on insertconflicttest(key, fruit) where key < 5;
== c1320294622a5fa2
create unique index t2_z_uidx on t2(z) nulls not distinct;
== ae26f516610c038f
create unlogged table gist_tbl (b box);
== 135c78a5cdb006fc
create view bpchar_view as
  select
    f1, f1::character(14) as f114, f1::bpchar as f1n,
    f2, f2::character(14) as f214, f2::bpchar as f2n
  from bpchar_tbl;
== 17a4716bc47392b0
create view insertconflictv as
  select * from insertconflict with cascaded check option;
== 92bebee71c35b067
create view tt20v as
select * from
  coalesce(1,2) as c,
  collation for ('x'::text) col,
  current_date as d,
  localtimestamp(3) as t,
  cast(1+2 as int4) as i4,
  cast(1+2 as int8) as i8,
  cast('foo' is normalized as boolean) as isn;
== ef535a213dfb7e87
create view tt21v as
select * from tt5 natural inner join tt6;
== 3f1db2edb20ae92b
create view tt22v as
select * from tt5 natural left join tt6;
== 5178e4ae5e6dc0d8
deallocate q;
== d11d1d23753da9be
delete from xx1 using lateral (select * from int4_tbl where f1 = x1) ss;
== ed495a12d1e9197f
do $$
begin
  assert NULL;  -- should fail
end;
$$;
== b761cf94f02b19bc
do $$
begin
  execute format($cmd$
    CREATE TEMP TABLE temptest (col text CHECK (col < %L)) ON COMMIT DROP
  $cmd$,
    (SELECT string_agg(g.i::text || ':' || random()::text, '|')
     FROM generate_series(1, 100) g(i)));
end$$;
== af9730aeebd4d487
do $$
declare a int[] := array[1,2];
begin
  a := a || 3;
  raise notice 'a = %', a;
end$$;
== 68cc66a8ae5efeea
do $outer$
begin
  for i in 1..10 loop
   begin
    execute $ex$
      do $$
      declare x int = 0;
      begin
        x := 1 / x;
      end;
      $$;
    $ex$;
  exception when division_by_zero then
    raise notice 'caught division by zero';
  end;
  end loop;
end;
$outer$;
== 8fc17dfd784f3901
drop database if exists test_database_exists (force);
== cdbbe917bfc8dd4a
drop domain ddef1 restrict;
== 9e50d4498ed1b01a
drop function dfunc(varchar, numeric);
== dc6b95f086f30133
drop procedure ptest10(in int, int, int);
== 5bcb28a8ff272dad
drop routine f1(), p1();
== d3055022a341ca8e
execute q (1, 1);
== 79de4842902f61d1
explain (analyze, costs off, summary off, timing off, buffers off)
select * from boolp where a = (select value from boolvalues where not value);
== de12359888d1906a
explain (analyze, costs off, summary off, timing off, buffers off)
select * from boolp where a = (select value from boolvalues where value);
== 081ac8105ce4cb7c
explain (analyze, costs off, summary off, timing off, buffers off)
select * from stable_qual_pruning
  where a = any(array['2000-02-01', localtimestamp]::timestamp[]);
== c4fb9e8c829dec91
explain (analyze, costs off, summary off, timing off, buffers off)
select * from stable_qual_pruning where a < localtimestamp;
== b43a167ba6bee782
explain (costs off)
  select * from permtest_parent p1 inner join permtest_parent p2
  on p1.a = p2.a and left(p1.c, 3) ~ 'a1$';
== 5872ff02bbcf9aa2
explain (costs off)
SELECT thousand, tenthous FROM tenk1
UNION ALL
SELECT thousand, random()::integer FROM tenk1
ORDER BY thousand, tenthous;
== 6d49152cc8246f12
explain (costs off)
select * from int4_tbl o where exists
  (select 1 from int4_tbl i where i.f1=o.f1 limit null);
== 448d33fc42bd4ae2
explain (costs off)
select * from int4_tbl t1
  left join ((select t2.f1 from int4_tbl t2
                left join int4_tbl t3 on t2.f1 > 0
                where t2.f1 <> coalesce(t3.f1, -1)) s
             left join tenk1 t4 on s.f1 > 1)
    on s.f1 = t1.f1;
== 633196cf5a10eb7f
explain (costs off)
select * from int4_tbl t1,
  lateral (select * from int4_tbl t2 inner join int4_tbl t3 on t1.f1 = 1
           inner join (int4_tbl t4 left join int4_tbl t5 on true) on true) ss;
== 1789f6fc5468ea01
explain (costs off)
select * from int8_tbl t1 left join
  (int8_tbl t2 inner join int8_tbl t3 on false
   left join int8_tbl t4 on t2.q2 = t4.q2)
on t1.q1 = t2.q1;
== 83d9ce0fcfb978dd
explain (costs off)
select * from partitioned where row(a,b)::partitioned = '(1,2)'::partitioned;
== ecbe8854b4035e0e
explain (costs off)
select * from tenk1 t1
left join lateral
  (select t1.tenthous from tenk2 t2 union all (values(1)))
on true limit 1;
== 3fcde3e7fe7286bd
explain (costs off)
select 1 from
  int4_tbl i4
  left join int8_tbl i8 on i4.f1 is not null
  left join (select 1 as a) ss1 on null
  join int4_tbl i42 on ss1.a is null or i8.q1 <> i8.q2
  right join (select 2 as b) ss2
  on ss2.b < i4.f1;
== 7936830e04cb4111
explain (costs off)
select 1 from a t1
    left join a t2 on true
   inner join a t3 on true
    left join a t4 on t2.id = t4.id and t2.id = t3.id;
== 8c80530ef56a8ede
explain (costs off)
select d.* from d left join (select 1 as x from b group by distinct grouping sets((), ())) s
  on d.a = s.x;
== 41bf311bc56d0ad7
explain (costs off)
select ss1.x
from (select f1/2 as x from int4_tbl i4 left join a on a.id = i4.f1) ss1
     right join int8_tbl i8 on true
where current_user is not null;
== ea41ca7937fd3c2e
explain (costs off)
select t2.y,t2.z from t1 left join t2 on true group by t2.y,t2.z;
== 3bed86ca3e1daf47
explain (costs off) declare c1 cursor for select (select 42) as x;
== b8067ce64d752298
explain (costs off) insert into insertconflicttest values (1, 'Apple') on conflict (key) do select for key share returning *;
== ab9d0a1e2d12795a
explain (costs off) select * from bool_rp where b = false order by a;
== d27fcaa05c502f81
explain (costs off) select * from bool_rp where b = true order by a;
== 0879a13b37d4122f
explain (costs off) select * from boolpart where a is false and a is unknown;
== 91148d3b69fe5029
explain (costs off) select * from boolpart where a is not unknown and a is unknown;
== bbf8b86c50dd2715
explain (costs off) select * from coercepart where a !~ all ('{ab}');
== 115e955a3cfe4bfb
explain (costs off) select * from mc3p where a = 10 and abs(b) between 5 and 35;
== 8076f2c974c1fd48
explain (costs off) select * from pp_temp_parent where true;
== 2832845416df1088
explain (costs off) update pp_lp set value = 10 where a = 1;
== c2560038d3b62281
explain (costs off, analyze on, timing off, summary off, buffers off)
select * from onek2 where unique2 = 11 and stringu1 = 'ATAAAA';
== 0ef06394bdfe62ac
explain (verbose, costs off)
select *
from int8_tbl i8
  inner join
    (select (select true) as x
       from int4_tbl i4, lateral (select 1 as y limit 1) ss1
       where i4.f1 = 0) ss2 on true
  right join (select false as z) ss3 on true,
  lateral (select i8.q2 as q2l where x limit 1) ss4
where i8.q2 = 123;
== 57f1e9540b5ee209
explain (verbose, costs off)
select c1, c2
from (select case when false then remov.id else (select i41.f1) end as c1
      from int4_tbl i41 left join a remov on i41.f1 = remov.id) ss1
     right join int4_tbl i42 on false,
     lateral (select ss1.c1 as c2 from int4_tbl i43 join int4_tbl i44 on true
              offset 0) ss2;
== 572d46edfa5c9c0d
explain (verbose, costs off)
select current_date <@ daterange 'empty';
== 6cb244667b0fa33d
explain (verbose, costs off)
select daterange('2002-09-25'::date, 'Infinity', '[]') @> current_date;
== e1338f427a1916f0
explain (verbose, costs off)
select null::int[] union all select null::int[] union all select null::bigint[];
== 73df25be523f0762
explain (verbose, costs off)
select random()::int IN (1, 4, 8.0);
== 55121ef8cc2db691
explain update parted_tab set a = 2 where false;
== 1b486731784ed26a
fetch 1 in c1;
== dd04fd0ae530d7f4
fetch all in c1;
== fb808ffb62607b8c
fetch next in test1;
== dfc668ca76f6a3d9
grant create on schema mr_sch to regress_mr;
== e99030a2c37872dc
insert into System values ('orion', 'PC');
== 9c52fb110ab1e35c
insert into arr_pk_tbl values (1, '{3,4,5}') on conflict (pk)
  do update set f1[1] = excluded.f1[1], f1[3] = excluded.f1[3]
  returning pk, f1;
== 8fcbb1898adf8a74
insert into copyjsontest
  select g.i,
         CASE WHEN g.i % 2 = 0 THEN
           'line with '' in it: ' || g.i::text
         ELSE
           'line with " in it: ' || g.i::text
         END,
         'Mon Feb 10 17:32:01 1997 PST'
  from generate_series(1,5) as g(i);
== 2e1e4cbb7b3e4d2e
insert into excluded AS target values(1, '2') on conflict (key) do update set data = target.data RETURNING *;
== ce2c6e2f9325720d
insert into insertconflicttest as i values (23, 'Jackfruit') on conflict (key) do update set fruit = excluded.fruit
  where i.* != excluded.* returning *;
== ee2a9107c5abdf89
insert into insertconflicttest values (1) on conflict (key asc) do nothing;
== 25af41192e43c9f4
insert into insertconflicttest values (1) on conflict (key nulls last) do nothing;
== 3e277e36b5c192ef
insert into insertconflicttest values (1, 'Apple') on conflict (key) do select;
== 9355fee23ef06efb
insert into pagg_test
select (case x % 4 when 1 then null else x end), x % 10
from generate_series(1,5000) x;
== 2631b788a8519291
insert into parts (partnum, cost) values (1, 1234.56);
== fcc9326f7c2bfcf5
insert into people select ('Jim', f1, null)::fullname, current_date from pp;
== b0c9f28a5f4b3ea9
insert into public.brintest_multi (float4col) values (real 'nan');
== 9e65230572aeba26
insert into rw_view2 (aa,bb) values (1,'xxx')
  on conflict (aa) do select returning 1;
== 9b6187735dfada60
insert into shipped_view (ordnum, partnum, value)
    values (0, 1, (select cost from parts where partnum = '1'));
== da0034ddaf89c97a
insert into simple values (null, null);
== 2d6c19913e8e2529
insert into upsert values(8, 'blue') on conflict (key) do select for update where upsert.color = 'yellow trig modified' returning old.*, new.*, upsert.*;
== 7b32b2f4ec5f9563
insert into uv_iocu_view (a, b) values ('xyxyxy', 3)
   on conflict (a) do update set b = cast(excluded.two as float);
== b49fade2a309864f
insert into uv_upsert_checkopt values (1, 0, true)
  on conflict (id) do update set vis = true returning *;
== 41425f5c7dec8214
insert into volatile_partbound_test values (current_timestamp);
== 8fb9975d11d4822e
move 3 from cur;
== 7ac6315a6e9b3be4
prepare ab_q1 (int, int) as
select a from ab where a between $1 and $2 and b < 3;
== b3e9820af639f98d
prepare foom as merge into target t using (select 1 as sid) s on (t.tid = s.sid) when matched then update set balance = 1;
== 1ca437d6fac416be
prepare q as select current_user, * from rls_f();
== 7c336c2374377388
select
	jt.*
from
	jsonb_table_test jtt,
	json_table (
		jtt.js,'strict $[*]' as p
		columns (
			n for ordinality,
			a int path 'lax $.a' default -1 on empty,
			nested path 'strict $.b[*]' as pb columns (b_id for ordinality, b int path '$' ),
			nested path 'strict $.c[*]' as pc columns (c_id for ordinality, c int path '$' )
		)
	) jt;
== 3ed93793546be1ae
select
  'select tableoid::regclass,* from hp_prefix_test where ' ||
  string_agg(c.colname || case when g.s & (1 << c.colpos) = 0 then ' is null' else ' = ' || (colpos+1)::text end, ' and ' order by c.colpos)
from (values('a',0),('b',1),('c',2),('d',3)) c(colname, colpos), generate_Series(0,15) g(s)
group by g.s
order by g.s;
== e14fa2e8c1d54e7a
select
  query,
  js->0->'Plan'->'Plans'->0->'Actual Rows' as "return by index",
  js->0->'Plan'->'Rows Removed by Index Recheck' as "removed by recheck",
  (res_index = res_heap) as "match"
from
  (values
    ($$ i @> '{}' $$),
    ($$ j @> '{}' $$),
    ($$ i @> '{}' and j @> '{}' $$),
    ($$ i @> '{1}' $$),
    ($$ i @> '{1}' and j @> '{}' $$),
    ($$ i @> '{1}' and i @> '{}' and j @> '{}' $$),
    ($$ j @> '{10}' $$),
    ($$ j @> '{10}' and i @> '{}' $$),
    ($$ j @> '{10}' and j @> '{}' and i @> '{}' $$),
    ($$ i @> '{1}' and j @> '{10}' $$)
  ) q(query),
  lateral explain_query_json($$select * from t_gin_test_tbl where $$ || query) js,
  lateral execute_text_query_index($$select string_agg((i, j)::text, ' ') from t_gin_test_tbl where $$ || query) res_index,
  lateral execute_text_query_heap($$select string_agg((i, j)::text, ' ') from t_gin_test_tbl where $$ || query) res_heap;
== efa06ba20d59463b
select '"foo"'::json ->> 1;
== 4b1aa592cc94ebd8
select '1'::text in (select '1'::name union all select '1'::name);
== 35275f211cba7d32
select '1.0'::jsonb::float;
== 5903141ba150993a
select '30 days'::interval = '1 month'::interval as t;
== 21d5ba7426746c1e
select '42'::json #> array['0'];
== 68b7dce57b02aa7b
select '42'::jsonb #> '{}';
== 72363c77c8cfbf26
select 'NaN'::numeric ^ 0;
== c710d50351fd4000
select '[]'::jsonb #- '{a}';
== dcfe2defa6bcfd19
select '\.' as data;
== 149416d67f1a3902
select 'foo' ilike all (array['F%', '%O']);
== 991e89d9ed78c8a2
select 'foo' ilike any (array['%A', '%O']);
== deadfcaf49c03e25
select 'foo' like all (array['f%', '%b']);
== 92637472bd3fa4c3
select 'foo' like any (array['%a', '%b']);
== 5db05e3b1307a812
select '{0 second  ,0 second}'::interval[];
== d12abf91f53dd745
select ('123'::jsonb)[NULL];
== 8090c75f53588d25
select ('123.45'::jsonb).numeric;
== e2ede33a56c73706
select (-12.34) ^ 0.0;
== d7c868b4776d78d7
select (fn).first, substr((fn).last, 1, 20), length((fn).last) from people;
== 103fb4b41d137de1
select (row('Jim', 'Beam')).text;
== 95f64484f5ba28ab
select (select grouping(v1)) from (values ((select 1))) v(v1) group by cube(v1);
== dca26d442a90aebf
select * from
  int8_tbl t1 left join
  (select q1 as x, 42 as y from int8_tbl t2) ss
  on t1.q2 = ss.x
where
  1 = (select 1 from int8_tbl t3 where ss.y is not null limit 1)
order by 1,2;
== 668f9dad9008b073
select * from
  text_tbl t1
  inner join int8_tbl i8
  on i8.q2 = 456
  right join text_tbl t2
  on t1.f1 = 'doh!'
  left join int4_tbl i4
  on i8.q1 = i4.f1;
== 7b32748e15f43742
select * from (select a, b from phv_part) t
  where a is null
  group by grouping sets (a, b);
== 12c8dabf7293586a
select * from boolpart where a is not true and a is not false;
== 26042ffe5c6f4f72
select * from boolpart where a is true or a is not true;
== cbbf53d5e4c493bc
select * from int4_tbl t1
  left join lateral
    (select t1.f1 from int4_tbl t3 where t3.f1 = 0) s(x) on true
  join int4_tbl t2 on -s.x = t2.f1
where t1.f1 = 123456;
== bcd32334994c3bf8
select * from int4_tbl where
  (case when f1 in (select unique1 from tenk1 a) then f1 else null end) in
  (select ten from tenk1 b);
== 2e00dc16feda435d
select * from int8_tbl limit (case when random() < 0.5 then null::bigint end);
== d2a10c3ab426fa25
select * from int8_tbl offset (case when random() < 0.5 then null::bigint end);
== 4be166c0a5b81e70
select * from json_to_record('{"out": {"key": 1}}') as x(out json);
== 9a539cad68e7b5d7
select * from t_gin_test_tbl where array[0] <@ i;
== b6e5a7101ae7e6a6
select 0.12 ^ (-20);
== 446e35a9bde1cfa1
select 1 from ((select (select 1) as x) ss1 cross join int4_tbl i4) j
  where exists (select 1 from int4_tbl
                tablesample system ((j is null)::int * 100));
== f4d6f218ee81ab54
select 10.0 ^ -2147483647 as rounds_to_zero;
== d5762e4a90b772f7
select 12345678901234567890 % 123;
== 1f32430b73a2d1e0
select 1::numeric/0;
== 5f798986c8f73b53
select 33 * any (44);
== 8ac33bd5086e7279
select 33.4 > all (array[1,2,3]);
== 578d6557922b6ce8
select @@##@@ 24;
== bf949bcb9d823266
select B'001' & B'10';
== cbaa682164e3b031
select B'0010' # B'011101';
== 1ee1f3563743a7af
select ROW('ABC','DEF') ~<=~ ROW('DEF','ABC') as true;
== f14b06dc6423b8e7
select ROW('ABC','DEF') ~>=~ ROW('DEF','ABC') as false;
== 9169be8670c5a600
select ROW('ABC','DEF') ~~ ROW('DEF','ABC') as fail;
== 8c0a31a8b5ed575d
select ROW(1,2) < ROW(1,NULL) as null;
== c183bdb768d390a4
select ROW(1,2,3) <> ROW(1,NULL,4) as true;
== 212d72db54619646
select a, b, c
from (values (1, 2, 3), (4, null, 6), (7, 8, 9)) as t (a, b, c)
group by all rollup(a, b), rollup(a, c)
order by a, b, c;
== d81b2971000e9e77
select a, b, c
from (values (1, 2, 3), (4, null, 6), (7, 8, 9)) as t (a, b, c)
group by distinct rollup(a, b), rollup(a, c)
order by a, b, c;
== 8b1c10c6bf5f3145
select a, b, grouping(a,b), sum(v), count(*), max(v)
  from gstest1 group by rollup (a,b) order by coalesce(a,0)+coalesce(b,0);
== edb1872f67f7c0a6
select a, b, row_number() over (order by a, b nulls first)
from (values (1, 1), (2, 2)) as t (a, b) where a = b
group by grouping sets((a, b), (a));
== e8439bc4134bc32c
select a.q2, b.q1
  from int8_tbl a left join int8_tbl b on a.q2 = coalesce(b.q1, 1)
  where coalesce(b.q1, 1) > 0;
== 43387e7ed3589b89
select age(timestamp 'infinity', timestamp 'infinity');
== b077df15f94fb74a
select aggfns(distinct a,a,c order by c using ~<~,a)
  from (values (1,3,'foo'),(0,null,null),(2,2,'bar'),(3,1,'baz')) v(a,b,c),
       generate_series(1,2) i;
== d20b0d15449e2094
select array_agg(r order by r using <, r using *<)
  from (values (row(-0.0::float8)), (row(0.0::float8))) v(r);
== bc11955746610063
select atts.relid::regclass, s.* from pg_stats s join
    pg_attribute a on s.attname = a.attname and s.tablename =
    a.attrelid::regclass::text join (select unnest(indkey) attnum,
    indexrelid from pg_index i) atts on atts.attnum = a.attnum where
    schemaname != 'pg_catalog';
== f9dc075e47704a49
select concat_ws(',', variadic 10);
== 65e4538b7b99b379
select conname, obj_description(oid, 'pg_constraint') as desc
  from pg_constraint where conname like 'at_partitioned%'
  order by conname;
== 7acd975af9a070bc
select count(*) > 0 as ok, count(*) FILTER (WHERE error IS NOT NULL) = 0 AS no_err
  from pg_hba_file_rules;
== 2dcbfd60aa31f9f4
select count(*) from date_tbl
  where f1 between symmetric '1997-01-01' and '1998-01-01';
== ffd82724f983a81b
select count(*) from date_tbl
  where f1 not between '1997-01-01' and '1998-01-01';
== 42de816eed270d50
select count(*) from gstest2 group by grouping sets (()) having false;
== c1d2f21ace22d484
select count(*) from simple r join simple s using (id);
== 34eb65c92ada03a5
select dfunc('a'::text, 'b', flag => false);
== bddad33f1443677f
select dfunc('a'::text, 'b', flag => true);
== 0948a704714c1b9c
select dfunc(a =>+1);
== 038995402afffc07
select dfunc(a =>/**/1);
== 5d5967cc19c2021e
select distinct on (foobar) * from pg_database;
== 49faf57f15c2a7e6
select events & 4 != 0 AS upd,
       events & 8 != 0 AS ins,
       events & 16 != 0 AS del
  from pg_catalog.pg_relation_is_updatable('uv_pt'::regclass, false) t(events);
== d9fc3f95415370ac
select except select;
== 734c177961157d92
select exists(select * from nocolumns);
== 3e40d535fa2edb53
select explain_filter_to_json('explain (settings, format json) select * from int8_tbl i8') #> '{0,Settings,plan_cache_mode}';
== af128c010fff6f40
select foo from (select null offset 0) as foo;
== b25c99b5a8110883
select formarray(1, variadic array['x'::text]);
== 325afa298f102c9e
select format('%s, %s', variadic array[true, false]);
== 948b20058c456337
select generate_series(0,2) as s1, generate_series((random()*.1)::int,2) as s2;
== c8d2ef5777df30c0
select grouping((select t1.v from gstest5 t2 where id = t1.id)),
       (select t1.v from gstest5 t2 where id = t1.id) as s
from gstest5 t1
group by grouping sets(v, s)
order by case when grouping((select t1.v from gstest5 t2 where id = t1.id)) = 0
              then (select t1.v from gstest5 t2 where id = t1.id)
              else null end
         nulls first;
== e8b8c328511d714d
select has_table_privilege(current_user,'atest1','insert');
== dee8a24ffc601594
select i, left('ahoj', i), right('ahoj', i) from generate_series(-5, 5) t(i) order by i;
== 20eca7e3e5073bf1
select id, f_float4, first_value(id) over w, last_value(id) over w
from numerics
window w as (order by f_float4 range between
             'inf' preceding and 'inf' following);
== 68f991867fe8813a
select id, f_float4, first_value(id) over w, last_value(id) over w
from numerics
window w as (order by f_float4 range between
             1.1 preceding and 'NaN' following);
== f4658e9e8cbda147
select id, f_numeric, first_value(id) over w, last_value(id) over w
from numerics
window w as (order by f_numeric range between
             1 preceding and 1.1::numeric following);
== 2dbeb5a6d67ac847
select indexrelid::regclass, indrelid::regclass
  from pg_index where indexrelid::regclass::text like 'idxpart%';
== b6dd4bc9c32dbe72
select intersect select;
== ddb26c161c25835a
select jsonb '2' @@ '1';
== c10f547fe247faa1
select jsonb '{}' @? '$.*';
== f482215b26a45d89
select last(f) from fullname f;
== 360f12f78a79d330
select left('ahoj', (-2147483648)::int4), right('ahoj', (-2147483648)::int4);
== 808414864b135ac7
select make_interval(years := 'inf'::float::int);
== f9761cf286531b47
select max(enroll_date) over (order by salary range between 1 preceding and -2 following
	exclude ties), salary, enroll_date from empsalary;
== 9f185f92dd4e7c53
select not a from (values(true)) t(a) group by rollup(not a) having not not a;
== 97d636b1f82aaa48
select null from pg_database group by grouping sets (()) for update;
== aeb41f242ed444dc
select null::int >= all ('{}');
== c407778a64d8a64c
select p from
  (values (box(point(0,0), point(0.5,0.5))),
          (box(point(0.5,0.5), point(0.75,0.75))),
          (box(point(0.8,0.8), point(1.0,1.0)))) as v(bb)
cross join lateral
  (select p from gist_tbl where p <@ bb order by p <-> bb[0] limit 2) ss;
== d384b557cccd0bfc
select pg_typeof(coalesce(4::domainint4, 7));
== 6376f3cf544c34e0
select r, r is null as isnull, r is not null as isnotnull
from (values (1,row(1,2)), (1,row(null,null)), (1,null),
             (null,row(1,2)), (null,row(null,null)), (null,null) ) r(a,b);
== 79cfb5bb72fc24da
select row(1, 2)::testtype1 *= row(1, 2)::testtype1;
== 8dbc69ea94ccdab0
select row(1, 3)::testtype1 *> row(1, 2)::testtype1;
== eece915854004a6a
select row_to_json(s.*) from generate_series(11,14) with ordinality s;
== fa82bde669a92310
select scale(numeric 'NaN');
== ce161df3a53e85d9
select ss.z
from (select 1) s1 left join
  ((select 1) s2 left join (select 1 as x) v on true
   cross join (lateral (select coalesce(v.x, 0) as z, f1 from int4_tbl) ss
               cross join lateral (select ss.f1 offset 0) g))
  on true;
== 9855ad378a18dee0
select sum(c) from gstest2
  group by grouping sets(a, grouping sets(a, cube(b)))
  order by 1 desc;
== 78f9ce7fc34b1045
select sum(c) from gstest2
  group by grouping sets(grouping sets(rollup(c), grouping sets(cube(c))))
  order by 1 desc;
== 4bc49917845fac4f
select sum(salary) over (range between '1 year'::interval preceding and '2 years'::interval following
	exclude ties), salary, enroll_date from empsalary;
== 534abbf19505630d
select table_name, column_name, is_updatable
  from information_schema.columns where table_name = 'uv_ptv' order by column_name;
== f94740981cef1941
select ten, grouping(ten) from onek
group by (ten) having grouping(ten) >= 0
order by 2,1;
== 9bb2e2ff4a707a82
select ten, mode() within group (order by string4) from tenk1 group by ten;
== 3f6d42ae58322d97
select ten, sum(distinct four) filter (where four::text ~ '123') from onek a
group by ten;
== fc84e5b4e189f055
select ten, sum(distinct four) from onek a
group by ten
having exists (select 1 from onek b where sum(distinct a.four) = b.four);
== ee2639d28999c055
select to_hex(256::bigint*256::bigint*256::bigint*256::bigint - 1) AS "ffffffff";
== 9dc3468cd9a40fd2
select type, count(*) > 0 as ok FROM pg_wait_events
  where type <> 'InjectionPoint' group by type order by type COLLATE "C";
== 97e2130a59efef3c
select type, name, ident, level, total_bytes >= free_bytes
  from pg_backend_memory_contexts where level = 1;
== e062bda082ca998a
select union select;
== b4482227ba9a805c
select unique1, unique2 from tenk1
where (unique1, unique2) < any (select ten, ten from tenk1 where hundred < 3)
      and unique1 <= 20
order by 1;
== a05a3b21d0f0b71c
select v||'a', case grouping(v||'a') when 1 then 1 else 0 end, count(*)
  from unnest(array[1,1], array['a','b']) u(i,v)
 group by rollup(i, v||'a') order by 1,3;
== e672e073c7567e22
select v||'a', case when grouping(v||'a') = 1 then 1 else 0 end, count(*)
  from unnest(array[1,1], array['a','b']) u(i,v)
 group by rollup(i, v||'a') order by 1,3;
== 89352cbee34e170a
select websearch_to_tsquery('english', 'this is ----fine');
== aa4a3f2d7fb597a1
select x, last_value(x) over (order by x::smallint desc range between current row and 2147450885 following)
from generate_series(-32766, -32764) x;
== 2f2cc31cf57a4302
select x, last_value(x) over (order by x::smallint range between current row and 2147450884 following)
from generate_series(32764, 32766) x;
== a4ea6be8d533b688
select x, y,
       first_value(y) over w,
       last_value(y) over w
from
  (select x, x as y from generate_series(1,5) as x
   union all select null, 42
   union all select null, 43) ss
window w as
  (order by x asc nulls first range between 2 preceding and 2 following);
== 494ce699012c7ece
select x, y,
       first_value(y) over w,
       last_value(y) over w
from
  (select x, x as y from generate_series(1,5) as x
   union all select null, 42
   union all select null, 43) ss
window w as
  (order by x asc nulls last range between 2 preceding and 2 following);
== a6a280a9eb79eb0b
select xleast(1, variadic x => array[2,3]);
== 0c2170c88ca5cbdf
select yy.pkyy as yy_pkyy, yy.pkxx as yy_pkxx, yya.pkyy as yya_pkyy,
       xxa.pkxx as xxa_pkxx, xxb.pkxx as xxb_pkxx
from yy
     left join (SELECT * FROM yy where pkyy = 101) as yya ON yy.pkyy = yya.pkyy
     left join xx xxa on yya.pkxx = xxa.pkxx
     left join xx xxb on coalesce (xxa.pkxx, 1) = xxb.pkxx;
== 31aabca0892eeb82
set local timezone = 'UTC';
== d6d4919f06ee3fd8
set session role regress_priv_user1;
== b8dd11d455500011
set time zone default;
== e4004f1dd9a012f8
update arrtest1 set i[-7:-6] = array[-17,null], t[-7:-6] = array['m17',null];
== 92a450700f19cbf4
update domarrtest set
  testint4arr[1] = testint4arr[1] + 1,
  testint4arr[3] = testint4arr[3] - 1
where testchar4arr is null;
== e5b19efc24513b80
update people set fn.first = 'Jack';
== c293b6c47d6e180f
update some_tab set a = a + 1 where false returning b, a;
== ea09275acf533928
update xx1 set x2 = f1 from lateral (select * from int4_tbl where f1 = x1) ss;
== f7159a704d4e798a
vacuum analyze j3;
== af0e416de1ba0623
with contexts as (
  select * from pg_backend_memory_contexts
)
select count(*) > 1
from contexts c1, contexts c2
where c2.name = 'CacheMemoryContext'
and c1.path[c2.level] = c2.path[c2.level];
== d006d0fd3ae2edf4
with cte as not materialized (select s from generate_series(1,5) s)
select from cte union select from cte;
== ae2d71353739fb5b
with data(x) as (values (1::float8),(2::float8),(3::float8))
select covar_pop(x, 0::float8) from data;
== fd7ab71111b39893
with ordinality as (select 1 as x) select * from ordinality;
== ac1f57526b09e9ba
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set foo to true default false using foo
select * from search_graph;
== 223cf0e900e303a2
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set is_cycle to true default 55 using path
select * from search_graph;
== 33a4eb6de7a09b3a
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set is_cycle to true default false using label
select * from search_graph;
== 59c79cc659863525
with recursive search_graph(f, t, label) as (
	select * from graph g
	union all
	select g.*
	from graph g, search_graph sg
	where g.f = sg.t
) cycle f, t set label to true default false using path
select * from search_graph;
== fe17260ba2fb43ef
with recursive search_graph(f, t, label) as (
	select * from graph0 g
	union distinct
	select g.*
	from graph0 g, search_graph sg
	where g.f = sg.t
) search depth first by f, t set seq
select * from search_graph order by seq;
== 1fb3e89363c1ab33
with recursive search_graph(f, t, label, is_cycle, path) as (
	select *, false, array[row(g.f, g.t)] from graph g
	union all
	select g.*, row(g.f, g.t) = any(path), path || row(g.f, g.t)
	from graph g, search_graph sg
	where g.f = sg.t and not is_cycle
)
select * from search_graph order by path;
== 9d1d85aa2e381268
with recursive test as (
  select 0 as x
  union all
  select (x + 1) % 10
  from test
) cycle x set is_cycle using path
select * from test;
== c8076d9bc7c538ed
with recursive test as (
  select 1 as x
  union all
  select x + 1
  from test
) search breadth first by x set y
select * from test limit 5;
== 3b8821cd973ef583
with test_bytes as (
  select
    inbytes,
    description,
    (test_conv(inbytes || repeat('.', 3)::bytea, 'utf8', 'utf8')).error
  from utf8_verification_inputs
), test_padded as (
  select
    description,
    (test_conv(inbytes || repeat('.', 64)::bytea, 'utf8', 'utf8')).error
  from test_bytes
)
select
  description,
  b.error as orig_error,
  p.error as error_after_padding
from test_padded p
join test_bytes b
using (description)
where p.error is distinct from b.error
order by description;
== 9dbcdde738d16f1a
with testdata(bits) as (values
  -- small subnormals
  (x'00000001'),
  (x'00000002'), (x'00000003'),
  (x'00000010'), (x'00000011'), (x'00000100'), (x'00000101'),
  (x'00004000'), (x'00004001'), (x'00080000'), (x'00080001'),
  -- stress values
  (x'0053c4f4'),  -- 7693e-42
  (x'006c85c4'),  -- 996622e-44
  (x'0041ca76'),  -- 60419369e-46
  (x'004b7678'),  -- 6930161142e-48
  -- taken from upstream testsuite
  (x'00000007'),
  (x'00424fe2'),
  -- borderline between subnormal and normal
  (x'007ffff0'), (x'007ffff1'), (x'007ffffe'), (x'007fffff'))
select float4send(flt) as ibits,
       flt
  from (select bits::integer::xfloat4::float4 as flt
          from testdata
	offset 0) s;
== f797c5cc25987cb5
with viewer as (select 'bob' as id)
select count(*) from items
  left join follows on follows.item_id = items.id and follows.user_id = 'bob'
  left join viewer on true
where items.owner = viewer.id;
== e7b7d3174cb62924
$$;
== 02af430c6c91aeb9
$99999999999;
== 9d75f4dfeb0732fd
'
== 52fc0d0f8d4a8805
)
== 8a179c281b09023f
/*;
== 1ba428a55b7d1d47
1_;
== 97f9b2ec95a6bb3a
ALTER DOMAIN constraint_enforced_dom ADD CONSTRAINT the_constraint CHECK (value > 0) ENFORCED;
== 2ab48fe08f927997
ALTER DOMAIN constraint_enforced_dom ADD CONSTRAINT the_constraint CHECK (value > 0) NOT ENFORCED;
== 727b0bad145a5d4d
ALTER INDEX attmp_idx ALTER COLUMN 0 SET STATISTICS 1000;
== f9233941e81b312e
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA foo, bar (a, b);
== fef7acc61326dd7d
ALTER TABLE fktable ALTER CONSTRAINT fktable_fk_fkey ENFORCED NOT ENFORCED;
== 8afb70b310692256
ALTER TABLE fktable ALTER CONSTRAINT fktable_fk_fkey NOT DEFERRABLE INITIALLY DEFERRED;
== 47978f292c6d8cb7
ALTER TABLE fktable ALTER CONSTRAINT fktable_fk_fkey NOT VALID;
== 07ba139425c2c43f
ANALYZE a.b.c.d.e;
== e4c78f4d473dfa93
CREATE POLICY p1 ON document AS UGLY
    USING (dlevel <= (SELECT seclv FROM uaccount WHERE pguser = current_user));
== cf472847e0d85216
CREATE PUBLICATION testpub_error FOR pub_test2.tbl1;
== 157297265fdca8aa
CREATE PUBLICATION testpub_parsertst FOR TABLE pub_test.testpub_nopk, CURRENT_SCHEMA;
== 22bfc455e63a5e19
CREATE PUBLICATION testpub_parsertst FOR TABLES IN SCHEMA foo, test.foo;
== d82fb7c25b4413d9
CREATE PUBLICATION testpub_syntax3 FOR TABLES IN SCHEMA testpub_rf_schema1, testpub_rf_schema1 WHERE (a = 123);
== 3de3dc881bfe80aa
CREATE SCHEMA IF NOT EXISTS test_ns_schema_renamed -- fail, disallowed
       CREATE TABLE abc (
              a serial,
              b int UNIQUE
       );
== 1aab62216889b27d
CREATE TABLE gtest_err_8 (a int PRIMARY KEY, b int GENERATED BY DEFAULT AS (a * 2) STORED);
== abcd844dbd9866eb
CREATE TABLE partitioned (
    a int
) PARTITION BY MAGIC (a);
== cf5f4cd1dfa64c86
CREATE TRIGGER error_upd_and_col BEFORE UPDATE OR UPDATE OF a ON main_table
FOR EACH ROW EXECUTE PROCEDURE trigger_func('error_upd_and_col');
== a52227bc887b3d0c
E'\u12';
== e195f3e0d9f302c2
END "" ;
== 237edb25fc5636bf
SELECT  thousand
		FROM onek WHERE thousand < 5
		ORDER BY thousand FETCH FIRST 1 ROW WITH TIES FOR UPDATE SKIP LOCKED;
== 35fb769e3d618515
SELECT ''::text AS two, unique1, unique2, stringu1
		FROM onek WHERE unique1 > 50
		FETCH FIRST 2 ROW WITH TIES;
== b0db8e539dc6211c
SELECT * FROM JSON_TABLE(jsonb '{"a": 123}', '$' || '.' || 'a' COLUMNS (foo int));
== 4bc867ff853ea6da
SELECT * FROM XMLTABLE (ROW () PASSING null COLUMNS v1 timestamp __pg__is_not_null 1) AS f (v1);
== 67fc0f017ba97ed9
SELECT * FROM rngfuncb(42, 99) AS p(a,b';
== ad3d99462b9cb2fc
SELECT 0b;
== cb287706509c9ecd
SELECT 0o;
== cd4d4c753ee24d0a
SELECT 0x;
== 34ced70176d4f571
SELECT E'wrong: \U002FFFFF';
== 358b9b08dc0ad49f
SELECT JSON_ARRAY(RETURNING text FORMAT JSON ENCODING INVALID_ENCODING);
== 33324791431f25e3
SELECT U&'wrong: +0061' UESCAPE +;
== 25bf79f2d7ec1d7b
SELECT U&'wrong: \+2FFFFF';
== a5919b5cdb502468
SET
== f608a8d10edaef3c
U&'\00G1';
== a862c93518d67e71
U&'\D800'return new;
== e507f73bcec63de5
U&'x' UESCAPE '+';
== ccdbe9afa7f78f24
commit E'\ud83d' ;
== c60b7b15dcd449ab
create constraint trigger crtr
  after insert on foo no inherit
  for each row execute procedure foo ();
== a1e116672dfa68d8
create constraint trigger crtr
  after insert on foo not enforced
  for each row execute procedure foo ();
== 6468cad1cca3d886
create constraint trigger crtr
  after insert on foo not valid
  for each row execute procedure foo ();
== 4b3fe6395feb0e29
drop operator === (int4);
== b351c3eb575d10b4
end $1a ;
== 41d75f9c2d3b2fd2
select p, percentile_cont(p order by p) within group (order by x)  -- error
from generate_series(1,5) x,
     (values (0::float8),(0.1),(0.25),(0.4),(0.5),(0.6),(0.75),(0.9),(1)) v(p)
group by p order by p;
