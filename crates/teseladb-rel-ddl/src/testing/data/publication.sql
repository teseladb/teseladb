CREATE PUBLICATION testpub_default;
CREATE PUBLICATION testpub_ins_trunct WITH (publish = insert);
ALTER PUBLICATION testpub_default SET (publish = update);
CREATE PUBLICATION testpub_xxx WITH (foo);
CREATE PUBLICATION testpub_xxx WITH (publish = 'cluster, vacuum');
CREATE PUBLICATION testpub_xxx WITH (publish_via_partition_root = 'true', publish_via_partition_root = '0');
CREATE PUBLICATION testpub_xxx WITH (publish_generated_columns = stored, publish_generated_columns = none);
CREATE PUBLICATION testpub_xxx WITH (publish_generated_columns = foo);
CREATE PUBLICATION testpub_xxx WITH (publish_generated_columns);
ALTER PUBLICATION testpub_default SET (publish = 'insert, update, delete');
CREATE SCHEMA pub_test;
CREATE TABLE testpub_tbl1 (id serial primary key, data text);
CREATE TABLE pub_test.testpub_nopk (foo int, bar int);
CREATE VIEW testpub_view AS SELECT 1;
CREATE TABLE testpub_parted (a int) PARTITION BY LIST (a);
CREATE PUBLICATION testpub_foralltables FOR ALL TABLES WITH (publish = 'insert');
ALTER PUBLICATION testpub_foralltables SET (publish = 'insert, update');
CREATE TABLE testpub_tbl2 (id serial primary key, data text);
ALTER PUBLICATION testpub_foralltables ADD TABLE testpub_tbl2;
ALTER PUBLICATION testpub_foralltables DROP TABLE testpub_tbl2;
ALTER PUBLICATION testpub_foralltables SET TABLE pub_test.testpub_nopk;
ALTER PUBLICATION testpub_foralltables ADD TABLES IN SCHEMA pub_test;
ALTER PUBLICATION testpub_foralltables DROP TABLES IN SCHEMA pub_test;
ALTER PUBLICATION testpub_foralltables SET TABLES IN SCHEMA pub_test;
CREATE PUBLICATION testpub_fortable FOR TABLE testpub_tbl1;
ALTER PUBLICATION testpub_fortable ADD TABLES IN SCHEMA pub_test;
\pub testpub_fortable
ALTER PUBLICATION testpub_fortable DROP TABLES IN SCHEMA pub_test;
\pub testpub_fortable
ALTER PUBLICATION testpub_fortable SET TABLES IN SCHEMA pub_test;
\pub testpub_fortable
CREATE PUBLICATION testpub_forschema FOR TABLES IN SCHEMA pub_test;
CREATE PUBLICATION testpub_for_tbl_schema FOR TABLES IN SCHEMA pub_test, TABLE pub_test.testpub_nopk;
\pub testpub_for_tbl_schema
CREATE PUBLICATION testpub_parsertst FOR TABLE pub_test.testpub_nopk, CURRENT_SCHEMA;
CREATE PUBLICATION testpub_parsertst FOR TABLES IN SCHEMA foo, test.foo;
ALTER PUBLICATION testpub_forschema ADD TABLE pub_test.testpub_nopk;
\pub testpub_forschema
ALTER PUBLICATION testpub_forschema DROP TABLE pub_test.testpub_nopk;
\pub testpub_forschema
ALTER PUBLICATION testpub_forschema DROP TABLE pub_test.testpub_nopk;
ALTER PUBLICATION testpub_forschema SET TABLE pub_test.testpub_nopk;
\pub testpub_forschema
SELECT pubname, puballtables FROM pg_publication WHERE pubname = 'testpub_foralltables';
\pub testpub_foralltables
CREATE TABLE testpub_tbl3 (id serial primary key, data text);
CREATE PUBLICATION testpub_foralltables_excepttable FOR ALL TABLES EXCEPT (TABLE testpub_tbl1, testpub_tbl2, TABLE testpub_tbl3);
\pub testpub_foralltables_excepttable
CREATE PUBLICATION testpub_foralltables_excepttable1 FOR ALL TABLES EXCEPT (TABLE testpub_tbl1);
\pub testpub_foralltables_excepttable1
SELECT (pg_identify_object('pg_publication_rel'::regclass, pr.oid, 0)).*
FROM pg_publication_rel pr
JOIN pg_publication p ON p.oid = pr.prpubid
JOIN pg_class c ON c.oid = pr.prrelid
WHERE p.pubname = 'testpub_foralltables_excepttable1'
  AND c.relname = 'testpub_tbl1';
CREATE PUBLICATION testpub_describe FOR TABLE testpub_tbl1;
SELECT p.pubname,
       pg_describe_object('pg_publication_rel'::regclass, pr.oid, 0) AS description,
       pr.prexcept
FROM pg_publication_rel pr
JOIN pg_publication p ON p.oid = pr.prpubid
WHERE p.pubname IN ('testpub_describe', 'testpub_foralltables_excepttable1')
ORDER BY p.pubname;
DROP PUBLICATION testpub_describe;
CREATE PUBLICATION testpub_foralltables_excepttable2 FOR ALL TABLES EXCEPT (testpub_tbl1, testpub_tbl2);
CREATE TABLE testpub_exc_unlogged_tbl (a int);
CREATE PUBLICATION testpub_exc_unlogged FOR ALL TABLES EXCEPT (TABLE testpub_exc_unlogged_tbl);
ALTER TABLE testpub_exc_unlogged_tbl SET UNLOGGED;
DROP PUBLICATION testpub_exc_unlogged;
DROP TABLE testpub_exc_unlogged_tbl;
ALTER PUBLICATION testpub_foralltables_excepttable SET ALL TABLES EXCEPT (TABLE testpub_tbl2);
\pub testpub_foralltables_excepttable
ALTER PUBLICATION testpub_foralltables_excepttable SET ALL TABLES EXCEPT (TABLE testpub_tbl1, testpub_tbl2, TABLE testpub_tbl3);
\pub testpub_foralltables_excepttable
ALTER PUBLICATION testpub_foralltables_excepttable SET ALL TABLES;
\pub testpub_foralltables_excepttable
CREATE PUBLICATION testpub_forall_tbls_seqs;
ALTER PUBLICATION testpub_forall_tbls_seqs SET ALL TABLES, ALL SEQUENCES;
\pub testpub_forall_tbls_seqs
ALTER PUBLICATION testpub_forall_tbls_seqs SET ALL TABLES;
\pub testpub_forall_tbls_seqs
ALTER PUBLICATION testpub_forall_tbls_seqs SET ALL SEQUENCES;
\pub testpub_forall_tbls_seqs
ALTER PUBLICATION testpub_fortable SET ALL TABLES EXCEPT (TABLE testpub_tbl1);
ALTER PUBLICATION testpub_fortable SET ALL TABLES;
ALTER PUBLICATION testpub_fortable SET ALL SEQUENCES;
ALTER PUBLICATION testpub_forschema SET ALL TABLES EXCEPT (TABLE pub_test.testpub_nopk);
ALTER PUBLICATION testpub_forschema SET ALL TABLES;
ALTER PUBLICATION testpub_forschema SET ALL SEQUENCES;
DROP TABLE testpub_tbl2, testpub_tbl3;
DROP PUBLICATION testpub_foralltables, testpub_fortable, testpub_forschema, testpub_for_tbl_schema;
DROP PUBLICATION testpub_forall_tbls_seqs, testpub_foralltables_excepttable, testpub_foralltables_excepttable1;
CREATE TABLE testpub_tbl_parent (a int);
CREATE TABLE testpub_tbl_child (b text) INHERITS (testpub_tbl_parent);
CREATE PUBLICATION testpub3 FOR TABLE testpub_tbl_parent;
\pub testpub3
CREATE PUBLICATION testpub4 FOR TABLE ONLY testpub_tbl_parent;
\pub testpub4
CREATE PUBLICATION testpub5 FOR ALL TABLES EXCEPT (TABLE testpub_tbl_parent);
\pub testpub5
CREATE PUBLICATION testpub6 FOR ALL TABLES EXCEPT (TABLE testpub_tbl_parent *);
\pub testpub6
CREATE PUBLICATION testpub7 FOR ALL TABLES EXCEPT (TABLE ONLY testpub_tbl_parent);
\pub testpub7
DROP TABLE testpub_tbl_parent, testpub_tbl_child;
DROP PUBLICATION testpub3, testpub4, testpub5, testpub6, testpub7;
CREATE TABLE testpub_root(a int) PARTITION BY RANGE(a);
CREATE TABLE testpub_part1 PARTITION OF testpub_root FOR VALUES FROM (0) TO (100);
CREATE PUBLICATION testpub8 FOR ALL TABLES EXCEPT (TABLE testpub_root);
\pub testpub8
CREATE PUBLICATION testpub9 FOR ALL TABLES EXCEPT (TABLE testpub_part1);
CREATE TABLE "testpub Part2" PARTITION OF testpub_root FOR VALUES FROM (100) TO (200);
CREATE PUBLICATION testpub9 FOR ALL TABLES EXCEPT (TABLE "testpub Part2");
CREATE TABLE tab_main (a int) PARTITION BY RANGE(a);
ALTER TABLE tab_main ATTACH PARTITION testpub_root FOR VALUES FROM (0) TO (200);
DROP TABLE testpub_root, testpub_part1, "testpub Part2", tab_main;
DROP PUBLICATION testpub8;
CREATE SEQUENCE regress_pub_seq0;
CREATE SEQUENCE pub_test.regress_pub_seq1;
CREATE PUBLICATION regress_pub_forallsequences1 FOR ALL SEQUENCES;
SELECT pubname, puballtables, puballsequences FROM pg_publication WHERE pubname = 'regress_pub_forallsequences1';
\pub regress_pub_forallsequences1
CREATE PUBLICATION regress_pub_forallsequences2 FOR ALL SEQUENCES;
CREATE PUBLICATION regress_pub_for_allsequences_alltables FOR ALL SEQUENCES, ALL TABLES;
ALTER PUBLICATION regress_pub_for_allsequences_alltables SET (publish = 'insert');
ALTER PUBLICATION regress_pub_for_allsequences_alltables SET (publish_generated_columns = 'stored');
SELECT pubname, puballtables, puballsequences FROM pg_publication WHERE pubname = 'regress_pub_for_allsequences_alltables';
\pub regress_pub_for_allsequences_alltables
DROP SEQUENCE regress_pub_seq0, pub_test.regress_pub_seq1;
DROP PUBLICATION regress_pub_forallsequences1;
DROP PUBLICATION regress_pub_forallsequences2;
DROP PUBLICATION regress_pub_for_allsequences_alltables;
CREATE PUBLICATION regress_pub_for_allsequences_alltables FOR ALL SEQUENCES, ALL TABLES, ALL TABLES;
CREATE PUBLICATION regress_pub_for_allsequences_alltables FOR ALL SEQUENCES, ALL TABLES, ALL SEQUENCES;
CREATE PUBLICATION testpub_forparted;
CREATE PUBLICATION testpub_forparted1;
CREATE TABLE testpub_parted1 (LIKE testpub_parted);
CREATE TABLE testpub_parted2 (LIKE testpub_parted);
ALTER PUBLICATION testpub_forparted1 SET (publish='insert');
ALTER TABLE testpub_parted ATTACH PARTITION testpub_parted1 FOR VALUES IN (1);
ALTER TABLE testpub_parted ATTACH PARTITION testpub_parted2 FOR VALUES IN (2);
\upd testpub_parted1
ALTER PUBLICATION testpub_forparted ADD TABLE testpub_parted;
\pub testpub_forparted
\upd testpub_parted1
ALTER TABLE testpub_parted DETACH PARTITION testpub_parted1;
\upd testpub_parted1
ALTER PUBLICATION testpub_forparted SET (publish_via_partition_root = true);
\pub testpub_forparted
\upd testpub_parted2
ALTER PUBLICATION testpub_forparted DROP TABLE testpub_parted;
\upd testpub_parted2
DROP TABLE testpub_parted1, testpub_parted2;
DROP PUBLICATION testpub_forparted, testpub_forparted1;
