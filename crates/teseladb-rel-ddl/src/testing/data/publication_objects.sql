CREATE SCHEMA pub_test;
CREATE TABLE testpub_tbl1 (id serial primary key, data text);
CREATE TABLE pub_test.testpub_nopk (foo int, bar int);
CREATE VIEW testpub_view AS SELECT 1;
CREATE TABLE testpub_parted (a int) PARTITION BY LIST (a);
CREATE PUBLICATION testpub_default;
CREATE PUBLICATION testpub_ins_trunct WITH (publish = insert);
CREATE PUBLICATION testpub_fortbl FOR TABLE testpub_view;
CREATE TEMPORARY TABLE testpub_temptbl(a int);
CREATE PUBLICATION testpub_fortemptbl FOR TABLE testpub_temptbl;
DROP TABLE testpub_temptbl;
CREATE UNLOGGED TABLE testpub_unloggedtbl(a int);
CREATE PUBLICATION testpub_forunloggedtbl FOR TABLE testpub_unloggedtbl;
DROP TABLE testpub_unloggedtbl;
CREATE PUBLICATION testpub_forsystemtbl FOR TABLE pg_publication;
CREATE PUBLICATION testpub_fortbl FOR TABLE testpub_tbl1, pub_test.testpub_nopk;
ALTER PUBLICATION testpub_fortbl ADD TABLE testpub_tbl1;
CREATE PUBLICATION testpub_fortbl FOR TABLE testpub_tbl1;
\pub testpub_fortbl
ALTER PUBLICATION testpub_default ADD TABLE testpub_view;
ALTER PUBLICATION testpub_default ADD TABLE testpub_tbl1;
ALTER PUBLICATION testpub_default SET TABLE testpub_tbl1;
ALTER PUBLICATION testpub_default ADD TABLE pub_test.testpub_nopk;
ALTER PUBLICATION testpub_ins_trunct ADD TABLE pub_test.testpub_nopk, testpub_tbl1;
\pub testpub_default
ALTER PUBLICATION testpub_default DROP TABLE testpub_tbl1, pub_test.testpub_nopk;
ALTER PUBLICATION testpub_default DROP TABLE pub_test.testpub_nopk;
CREATE TABLE pub_test.testpub_addpk (id int not null, data int);
ALTER PUBLICATION testpub_default ADD TABLE pub_test.testpub_addpk;
CREATE UNIQUE INDEX testpub_addpk_id_idx ON pub_test.testpub_addpk(id);
\upd pub_test.testpub_addpk
ALTER TABLE pub_test.testpub_addpk ADD PRIMARY KEY USING INDEX testpub_addpk_id_idx;
\upd pub_test.testpub_addpk
DROP TABLE pub_test.testpub_addpk;
DROP TABLE testpub_parted;
DROP TABLE testpub_tbl1;
\pub testpub_default
ALTER PUBLICATION testpub_default RENAME TO testpub_foo;
ALTER PUBLICATION testpub_foo RENAME TO testpub_default;
CREATE SCHEMA pub_test1;
CREATE SCHEMA pub_test2;
CREATE SCHEMA pub_test3;
CREATE SCHEMA "CURRENT_SCHEMA";
CREATE TABLE pub_test1.tbl (id int, data text);
CREATE TABLE pub_test1.tbl1 (id serial primary key, data text);
CREATE TABLE pub_test2.tbl1 (id serial primary key, data text);
CREATE TABLE "CURRENT_SCHEMA"."CURRENT_SCHEMA"(id int);
CREATE PUBLICATION testpub1_forschema FOR TABLES IN SCHEMA pub_test1;
\pub testpub1_forschema
CREATE PUBLICATION testpub2_forschema FOR TABLES IN SCHEMA pub_test1, pub_test2, pub_test3;
\pub testpub2_forschema
CREATE PUBLICATION testpub3_forschema FOR TABLES IN SCHEMA CURRENT_SCHEMA;
CREATE PUBLICATION testpub4_forschema FOR TABLES IN SCHEMA "CURRENT_SCHEMA";
CREATE PUBLICATION testpub5_forschema FOR TABLES IN SCHEMA CURRENT_SCHEMA, "CURRENT_SCHEMA";
CREATE PUBLICATION testpub6_forschema FOR TABLES IN SCHEMA "CURRENT_SCHEMA", CURRENT_SCHEMA;
CREATE PUBLICATION testpub_fortable FOR TABLE "CURRENT_SCHEMA"."CURRENT_SCHEMA";
\pub testpub3_forschema
\pub testpub4_forschema
\pub testpub5_forschema
\pub testpub6_forschema
\pub testpub_fortable
CREATE PUBLICATION testpub_forschema1 FOR CURRENT_SCHEMA;
CREATE PUBLICATION testpub_forschema1 FOR TABLE CURRENT_SCHEMA;
CREATE PUBLICATION testpub_forschema FOR TABLES IN SCHEMA non_existent_schema;
CREATE PUBLICATION testpub_forschema FOR TABLES IN SCHEMA pg_catalog;
CREATE PUBLICATION testpub1_forschema1 FOR TABLES IN SCHEMA testpub_view;
DROP SCHEMA pub_test3;
\pub testpub2_forschema
ALTER SCHEMA pub_test1 RENAME to pub_test1_renamed;
\pub testpub2_forschema
ALTER SCHEMA pub_test1_renamed RENAME to pub_test1;
\pub testpub2_forschema
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA pub_test2;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA non_existent_schema;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA pub_test1;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema DROP TABLES IN SCHEMA pub_test2;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema DROP TABLES IN SCHEMA pub_test2;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema DROP TABLES IN SCHEMA non_existent_schema;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema DROP TABLES IN SCHEMA pub_test1;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema SET TABLES IN SCHEMA pub_test1, pub_test2;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema SET TABLES IN SCHEMA non_existent_schema;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema SET TABLES IN SCHEMA pub_test1, pub_test1;
\pub testpub1_forschema
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA foo (a, b);
ALTER PUBLICATION testpub1_forschema ADD TABLES IN SCHEMA foo, bar (a, b);
ALTER PUBLICATION testpub2_forschema DROP TABLES IN SCHEMA pub_test1;
DROP PUBLICATION testpub3_forschema, testpub4_forschema, testpub5_forschema, testpub6_forschema, testpub_fortable;
DROP SCHEMA "CURRENT_SCHEMA" CASCADE;
\upd pub_test1.tbl
ALTER PUBLICATION testpub1_forschema DROP TABLES IN SCHEMA pub_test1;
\upd pub_test1.tbl
ALTER PUBLICATION testpub1_forschema SET TABLES IN SCHEMA pub_test1;
\upd pub_test1.tbl
CREATE SCHEMA pub_testpart1;
CREATE SCHEMA pub_testpart2;
CREATE TABLE pub_testpart1.parent1 (a int) partition by list (a);
CREATE TABLE pub_testpart2.child_parent1 partition of pub_testpart1.parent1 for values in (1);
\upd pub_testpart2.child_parent1
CREATE PUBLICATION testpubpart_forschema FOR TABLES IN SCHEMA pub_testpart1;
\upd pub_testpart2.child_parent1
DROP PUBLICATION testpubpart_forschema;
CREATE TABLE pub_testpart2.parent2 (a int) partition by list (a);
CREATE TABLE pub_testpart1.child_parent2 partition of pub_testpart2.parent2 for values in (1);
\upd pub_testpart1.child_parent2
CREATE PUBLICATION testpubpart_forschema FOR TABLES IN SCHEMA pub_testpart2;
\upd pub_testpart2.child_parent1
\upd pub_testpart1.child_parent2
CREATE PUBLICATION testpub3_forschema;
\pub testpub3_forschema
ALTER PUBLICATION testpub3_forschema SET TABLES IN SCHEMA pub_test1;
\pub testpub3_forschema
CREATE PUBLICATION testpub_forschema_fortable FOR TABLES IN SCHEMA pub_test1, TABLE pub_test2.tbl1;
CREATE PUBLICATION testpub_fortable_forschema FOR TABLE pub_test2.tbl1, TABLES IN SCHEMA pub_test1;
\pub testpub_forschema_fortable
\pub testpub_fortable_forschema
CREATE PUBLICATION testpub_error FOR pub_test2.tbl1;
DROP PUBLICATION testpub_default;
DROP PUBLICATION testpub_ins_trunct;
DROP PUBLICATION testpub_fortbl;
DROP PUBLICATION testpub1_forschema;
DROP PUBLICATION testpub2_forschema;
DROP PUBLICATION testpub3_forschema;
DROP PUBLICATION testpub_forschema_fortable;
DROP PUBLICATION testpub_fortable_forschema;
DROP PUBLICATION testpubpart_forschema;
DROP SCHEMA pub_test CASCADE;
DROP SCHEMA pub_test1 CASCADE;
DROP SCHEMA pub_test2 CASCADE;
DROP SCHEMA pub_testpart1 CASCADE;
DROP SCHEMA pub_testpart2 CASCADE;
CREATE SCHEMA sch1;
CREATE SCHEMA sch2;
CREATE TABLE sch1.tbl1 (a int) PARTITION BY RANGE(a);
CREATE TABLE sch2.tbl1_part1 PARTITION OF sch1.tbl1 FOR VALUES FROM (1) to (10);
CREATE PUBLICATION pub FOR TABLES IN SCHEMA sch2 WITH (PUBLISH_VIA_PARTITION_ROOT=1);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
DROP PUBLICATION pub;
CREATE PUBLICATION pub FOR TABLE sch2.tbl1_part1 WITH (PUBLISH_VIA_PARTITION_ROOT=1);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
ALTER PUBLICATION pub ADD TABLE sch1.tbl1;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
DROP PUBLICATION pub;
CREATE PUBLICATION pub FOR TABLES IN SCHEMA sch2 WITH (PUBLISH_VIA_PARTITION_ROOT=0);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
DROP PUBLICATION pub;
CREATE PUBLICATION pub FOR TABLE sch2.tbl1_part1 WITH (PUBLISH_VIA_PARTITION_ROOT=0);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
ALTER PUBLICATION pub ADD TABLE sch1.tbl1;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
DROP PUBLICATION pub;
DROP TABLE sch2.tbl1_part1;
DROP TABLE sch1.tbl1;
CREATE TABLE sch1.tbl1 (a int) PARTITION BY RANGE(a);
CREATE TABLE sch1.tbl1_part1 PARTITION OF sch1.tbl1 FOR VALUES FROM (1) to (10);
CREATE TABLE sch1.tbl1_part2 PARTITION OF sch1.tbl1 FOR VALUES FROM (10) to (20);
CREATE TABLE sch1.tbl1_part3 (a int) PARTITION BY RANGE(a);
ALTER TABLE sch1.tbl1 ATTACH PARTITION sch1.tbl1_part3 FOR VALUES FROM (20) to (30);
CREATE PUBLICATION pub FOR TABLES IN SCHEMA sch1 WITH (PUBLISH_VIA_PARTITION_ROOT=1);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub');
DROP PUBLICATION pub;
DROP TABLE sch1.tbl1;
DROP SCHEMA sch1 cascade;
DROP SCHEMA sch2 cascade;
CREATE PUBLICATION pub1 FOR ALL TABLES WITH (publish_generated_columns = stored);
\pub pub1
CREATE PUBLICATION pub2 FOR ALL TABLES WITH (publish_generated_columns = none);
\pub pub2
DROP PUBLICATION pub1;
DROP PUBLICATION pub2;
CREATE TABLE gencols (a int, gen1 int GENERATED ALWAYS AS (a * 2) STORED);
CREATE PUBLICATION pub1 FOR table gencols(a, gen1) WITH (publish_generated_columns = none);
\pub pub1
CREATE PUBLICATION pub2 FOR table gencols(a, gen1) WITH (publish_generated_columns = stored);
\pub pub2
ALTER PUBLICATION pub2 SET (publish_generated_columns = none);
\pub pub2
ALTER PUBLICATION pub2 SET TABLE gencols(a);
\pub pub2
ALTER PUBLICATION pub2 SET TABLE gencols(a, gen1);
\pub pub2
DROP PUBLICATION pub1;
DROP PUBLICATION pub2;
DROP TABLE gencols;
CREATE TABLE testpub_insert_onconfl_no_ri (a int unique, b int);
CREATE TABLE testpub_insert_onconfl_parted (a int unique, b int) PARTITION by RANGE (a);
CREATE TABLE testpub_insert_onconfl_part_no_ri PARTITION OF testpub_insert_onconfl_parted FOR VALUES FROM (1) TO (10);
CREATE PUBLICATION pub1 FOR ALL TABLES;
DROP PUBLICATION pub1;
DROP TABLE testpub_insert_onconfl_no_ri;
DROP TABLE testpub_insert_onconfl_parted;
CREATE TABLE testpub_merge_no_ri (a int, b int);
CREATE TABLE testpub_merge_pk (a int primary key, b int);
CREATE PUBLICATION pub1 FOR ALL TABLES;
DROP PUBLICATION pub1;
DROP TABLE testpub_merge_no_ri;
DROP TABLE testpub_merge_pk;
CREATE SCHEMA gpt_test_sch;
CREATE TABLE gpt_test_sch.tbl_sch (id int);
CREATE TABLE tbl_normal (id int);
CREATE TABLE tbl_parent (id1 int, id2 int, id3 int) PARTITION BY RANGE (id1);
CREATE TABLE tbl_part1 PARTITION OF tbl_parent FOR VALUES FROM (1) TO (10);
CREATE VIEW gpt_test_view AS SELECT * FROM tbl_normal;
CREATE PUBLICATION pub_all FOR ALL TABLES WITH (publish_via_partition_root = true);
CREATE PUBLICATION pub_all_no_viaroot FOR ALL TABLES WITH (publish_via_partition_root = false);
CREATE PUBLICATION pub_all_except FOR ALL TABLES EXCEPT (TABLE tbl_parent, gpt_test_sch.tbl_sch) WITH (publish_via_partition_root = true);
CREATE PUBLICATION pub_all_except_no_viaroot FOR ALL TABLES EXCEPT (TABLE tbl_parent, gpt_test_sch.tbl_sch) WITH (publish_via_partition_root = false);
CREATE PUBLICATION pub_schema FOR TABLES IN SCHEMA gpt_test_sch;
CREATE PUBLICATION pub_normal FOR TABLE tbl_normal WHERE (id < 10);
CREATE PUBLICATION pub_part_leaf FOR TABLE tbl_part1 WITH (publish_via_partition_root = false);
CREATE PUBLICATION pub_part_parent FOR TABLE tbl_parent (id1, id2) WHERE (id1 = 10) WITH (publish_via_partition_root = true);
CREATE PUBLICATION pub_part_parent_no_viaroot FOR TABLE tbl_parent WITH (publish_via_partition_root = false);
CREATE PUBLICATION pub_part_parent_child FOR TABLE tbl_parent, tbl_part1 WITH (publish_via_partition_root = true);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_normal'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_normal'], 'gpt_test_sch.tbl_sch'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_schema'], 'gpt_test_sch.tbl_sch'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_schema'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent_no_viaroot'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent_no_viaroot'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_leaf'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_leaf'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_no_viaroot'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_no_viaroot'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent_child'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent_child'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except'], 'gpt_test_sch.tbl_sch'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except_no_viaroot'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except_no_viaroot'], 'gpt_test_sch.tbl_sch'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except_no_viaroot'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all_except_no_viaroot'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all', 'pub_normal'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent', 'pub_part_parent_no_viaroot'], 'tbl_parent'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_part_parent', 'pub_all'], 'tbl_part1'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['no_such_pub'], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_all'], 'gpt_test_view'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY[]::text[], 'tbl_normal'::regclass::oid) ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(ARRAY['pub_normal'], 0::oid);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub_part_parent', 'pub_part_parent_child', 'pub_part_leaf') ORDER BY pubid, relid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub_part_parent_no_viaroot');
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub_schema', 'pub_normal') ORDER BY pubid;
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('nope');
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables(NULL);
SELECT relid::regclass, attrs, qual IS NOT NULL FROM pg_get_publication_tables('pub_normal', NULL);
SELECT pg_relation_is_publishable('tbl_normal'), pg_relation_is_publishable('gpt_test_view'), pg_relation_is_publishable('pg_class'), pg_relation_is_publishable(1);
CREATE SEQUENCE one_seq;
CREATE PUBLICATION pub_seq FOR ALL SEQUENCES;
SELECT count(*) FROM pg_get_publication_sequences('pub_seq') WHERE relid = 'one_seq'::regclass;
SELECT count(*) FROM pg_get_publication_sequences('pub_all');
SELECT * FROM pg_get_publication_sequences('nope');
DROP PUBLICATION pub_seq;
DROP SEQUENCE one_seq;
DROP PUBLICATION pub_all;
DROP PUBLICATION pub_all_no_viaroot;
DROP PUBLICATION pub_all_except;
DROP PUBLICATION pub_all_except_no_viaroot;
DROP PUBLICATION pub_schema;
DROP PUBLICATION pub_normal;
DROP PUBLICATION pub_part_leaf;
DROP PUBLICATION pub_part_parent;
DROP PUBLICATION pub_part_parent_no_viaroot;
DROP PUBLICATION pub_part_parent_child;
DROP VIEW gpt_test_view;
DROP TABLE tbl_normal, tbl_parent, tbl_part1;
DROP SCHEMA gpt_test_sch CASCADE;
CREATE SCHEMA pubme;
CREATE TABLE pubme.t0 (c int, d int);
CREATE TABLE pubme.t1 (c int);
CREATE SCHEMA pubme2;
CREATE TABLE pubme2.t0 (c int, d int);
CREATE PUBLICATION dump_pub_qual_1ct FOR
  TABLE ONLY pubme.t0 (c, d) WHERE (c > 0);
CREATE PUBLICATION dump_pub_qual_2ct FOR
  TABLE ONLY pubme.t0 (c) WHERE (c > 0),
  TABLE ONLY pubme.t1 (c);
CREATE PUBLICATION dump_pub_nsp_1ct FOR
  TABLES IN SCHEMA pubme;
CREATE PUBLICATION dump_pub_nsp_2ct FOR
  TABLES IN SCHEMA pubme,
  TABLES IN SCHEMA pubme2;
CREATE PUBLICATION dump_pub_all FOR
  TABLE ONLY pubme.t0,
  TABLE ONLY pubme.t1 WHERE (c < 0),
  TABLES IN SCHEMA pubme,
  TABLES IN SCHEMA pubme2
  WITH (publish_via_partition_root = true);
