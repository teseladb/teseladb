\role g_1
\role g_2
\role g_3
create schema lane2;
grant usage, create on schema lane to g_1, g_2, g_3;
grant usage, create on schema lane2 to g_1, g_2, g_3;
CREATE OPERATOR FAMILY alt_opf1 USING hash;
CREATE OPERATOR FAMILY alt_opf2 USING hash;
ALTER OPERATOR FAMILY alt_opf1 USING hash OWNER TO g_1;
ALTER OPERATOR FAMILY alt_opf2 USING hash OWNER TO g_1;
CREATE OPERATOR CLASS alt_opc1 FOR TYPE uuid USING hash AS STORAGE uuid;
CREATE OPERATOR CLASS alt_opc2 FOR TYPE uuid USING hash AS STORAGE uuid;
ALTER OPERATOR CLASS alt_opc1 USING hash OWNER TO g_1;
ALTER OPERATOR CLASS alt_opc2 USING hash OWNER TO g_1;
\as g_1
ALTER OPERATOR FAMILY alt_opf1 USING hash RENAME TO alt_opf2;
ALTER OPERATOR FAMILY alt_opf1 USING hash RENAME TO alt_opf3;
ALTER OPERATOR FAMILY alt_opf2 USING hash OWNER TO g_2;
ALTER OPERATOR FAMILY alt_opf2 USING hash OWNER TO g_3;
ALTER OPERATOR FAMILY alt_opf2 USING hash SET SCHEMA lane2;
ALTER OPERATOR CLASS alt_opc1 USING hash RENAME TO alt_opc2;
ALTER OPERATOR CLASS alt_opc1 USING hash RENAME TO alt_opc3;
ALTER OPERATOR CLASS alt_opc2 USING hash OWNER TO g_2;
ALTER OPERATOR CLASS alt_opc2 USING hash OWNER TO g_3;
ALTER OPERATOR CLASS alt_opc2 USING hash SET SCHEMA lane2;
\as
CREATE OPERATOR FAMILY alt_opf1 USING hash;
CREATE OPERATOR FAMILY alt_opf2 USING hash;
ALTER OPERATOR FAMILY alt_opf1 USING hash OWNER TO g_2;
ALTER OPERATOR FAMILY alt_opf2 USING hash OWNER TO g_2;
CREATE OPERATOR CLASS alt_opc1 FOR TYPE macaddr USING hash AS STORAGE macaddr;
CREATE OPERATOR CLASS alt_opc2 FOR TYPE macaddr USING hash AS STORAGE macaddr;
ALTER OPERATOR CLASS alt_opc1 USING hash OWNER TO g_2;
ALTER OPERATOR CLASS alt_opc2 USING hash OWNER TO g_2;
\as g_2
ALTER OPERATOR FAMILY alt_opf3 USING hash RENAME TO alt_opf4;
ALTER OPERATOR FAMILY alt_opf1 USING hash RENAME TO alt_opf4;
ALTER OPERATOR FAMILY alt_opf3 USING hash OWNER TO g_2;
ALTER OPERATOR FAMILY alt_opf2 USING hash OWNER TO g_3;
ALTER OPERATOR FAMILY alt_opf3 USING hash SET SCHEMA lane2;
ALTER OPERATOR FAMILY alt_opf2 USING hash SET SCHEMA lane2;
ALTER OPERATOR CLASS alt_opc3 USING hash RENAME TO alt_opc4;
ALTER OPERATOR CLASS alt_opc1 USING hash RENAME TO alt_opc4;
ALTER OPERATOR CLASS alt_opc3 USING hash OWNER TO g_2;
ALTER OPERATOR CLASS alt_opc2 USING hash OWNER TO g_3;
ALTER OPERATOR CLASS alt_opc3 USING hash SET SCHEMA lane2;
ALTER OPERATOR CLASS alt_opc2 USING hash SET SCHEMA lane2;
\as
select nspname, opfname, amname, case when opfowner = 10 then 'super' else opfowner::regrole::text end from pg_opfamily o join pg_am m on opfmethod = m.oid join pg_namespace n on n.oid = opfnamespace where nspname like 'lane%' order by 1, 2;
select nspname, opcname, amname, case when opcowner = 10 then 'super' else opcowner::regrole::text end, opcfamily::text = '0', opcintype::regtype, opcdefault, opckeytype::regtype from pg_opclass o join pg_am m on opcmethod = m.oid join pg_namespace n on n.oid = opcnamespace where nspname like 'lane%' order by 1, 2;
CREATE OPERATOR FAMILY alt_opf4 USING btree;
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD
  OPERATOR 1 < (int4, int2) ,
  OPERATOR 2 <= (int4, int2) ,
  OPERATOR 3 = (int4, int2) ,
  OPERATOR 4 >= (int4, int2) ,
  OPERATOR 5 > (int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf4 USING btree DROP
  OPERATOR 1 (int4, int2) ,
  OPERATOR 2 (int4, int2) ,
  OPERATOR 3 (int4, int2) ,
  OPERATOR 4 (int4, int2) ,
  OPERATOR 5 (int4, int2) ,
  FUNCTION 1 (int4, int2) ;
DROP OPERATOR FAMILY alt_opf4 USING btree;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf4 USING btree;
ALTER OPERATOR FAMILY alt_opf4 USING invalid_index_method ADD  OPERATOR 1 < (int4, int2);
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD OPERATOR 6 < (int4, int2);
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD OPERATOR 0 < (int4, int2);
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD OPERATOR 1 < ;
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD FUNCTION 0 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD FUNCTION 7 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf4 USING btree ADD STORAGE invalid_storage;
DROP OPERATOR FAMILY alt_opf4 USING btree;
CREATE OPERATOR FAMILY alt_opf5 USING btree;
\as g_2
ALTER OPERATOR FAMILY alt_opf5 USING btree ADD OPERATOR 1 < (int4, int2), FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
\as
DROP OPERATOR FAMILY alt_opf5 USING btree;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf6 USING btree;
\as g_2
ALTER OPERATOR FAMILY alt_opf6 USING btree ADD OPERATOR 1 < (int4, int2);
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf7 USING btree;
ALTER OPERATOR FAMILY alt_opf7 USING btree ADD OPERATOR 1 < (int4, int2);
ALTER OPERATOR FAMILY alt_opf7 USING btree DROP OPERATOR 1 (int4, int2, int8);
DROP OPERATOR FAMILY alt_opf7 USING btree;
CREATE OPERATOR FAMILY alt_opf8 USING btree;
ALTER OPERATOR FAMILY alt_opf8 USING btree ADD OPERATOR 1 < (int4, int4);
DROP OPERATOR FAMILY alt_opf8 USING btree;
CREATE OPERATOR FAMILY alt_opf9 USING gist;
ALTER OPERATOR FAMILY alt_opf9 USING gist ADD OPERATOR 1 < (int4, int4) FOR ORDER BY float_ops;
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
DROP OPERATOR FAMILY alt_opf9 USING gist;
CREATE OPERATOR FAMILY alt_opf10 USING btree;
ALTER OPERATOR FAMILY alt_opf10 USING btree ADD OPERATOR 1 < (int4, int4) FOR ORDER BY float_ops;
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
DROP OPERATOR FAMILY alt_opf10 USING btree;
CREATE OPERATOR FAMILY alt_opf11 USING gist;
ALTER OPERATOR FAMILY alt_opf11 USING gist ADD OPERATOR 1 < (int4, int4) FOR ORDER BY float_ops;
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf11 USING gist DROP OPERATOR 1 (int4, int4);
DROP OPERATOR FAMILY alt_opf11 USING gist;
CREATE OPERATOR FAMILY alt_opf12 USING btree;
CREATE FUNCTION fn_opf12  (int4, int2) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
ALTER OPERATOR FAMILY alt_opf12 USING btree ADD FUNCTION 1 fn_opf12(int4, int2);
DROP OPERATOR FAMILY alt_opf12 USING btree;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf13 USING hash;
CREATE FUNCTION fn_opf13  (int4) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
ALTER OPERATOR FAMILY alt_opf13 USING hash ADD FUNCTION 1 fn_opf13(int4);
DROP OPERATOR FAMILY alt_opf13 USING hash;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf14 USING btree;
CREATE FUNCTION fn_opf14 (int4) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
ALTER OPERATOR FAMILY alt_opf14 USING btree ADD FUNCTION 1 fn_opf14(int4);
DROP OPERATOR FAMILY alt_opf14 USING btree;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf15 USING hash;
CREATE FUNCTION fn_opf15 (int4, int2) RETURNS BIGINT AS 'SELECT NULL::BIGINT;' LANGUAGE SQL;
ALTER OPERATOR FAMILY alt_opf15 USING hash ADD FUNCTION 1 fn_opf15(int4, int2);
DROP OPERATOR FAMILY alt_opf15 USING hash;
\as
drop operator family if exists alt_opf6 using btree;
CREATE OPERATOR FAMILY alt_opf16 USING gist;
ALTER OPERATOR FAMILY alt_opf16 USING gist ADD FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
DROP OPERATOR FAMILY alt_opf16 USING gist;
CREATE OPERATOR FAMILY alt_opf17 USING btree;
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD OPERATOR 1 < (int4, int4), OPERATOR 1 < (int4, int4);
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD OPERATOR 1 < (int4, int4);
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD OPERATOR 1 < (int4, int4);
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD
  OPERATOR 1 < (int4, int2) ,
  OPERATOR 2 <= (int4, int2) ,
  OPERATOR 3 = (int4, int2) ,
  OPERATOR 4 >= (int4, int2) ,
  OPERATOR 5 > (int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD
  OPERATOR 1 < (int4, int2) ,
  OPERATOR 2 <= (int4, int2) ,
  OPERATOR 3 = (int4, int2) ,
  OPERATOR 4 >= (int4, int2) ,
  OPERATOR 5 > (int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf17 USING btree ADD
  OPERATOR 1 < (int4, int2) ,
  OPERATOR 2 <= (int4, int2) ,
  OPERATOR 3 = (int4, int2) ,
  OPERATOR 4 >= (int4, int2) ,
  OPERATOR 5 > (int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
DROP OPERATOR FAMILY alt_opf17 USING btree;
CREATE OPERATOR FAMILY alt_opf18 USING btree;
ALTER OPERATOR FAMILY alt_opf18 USING btree DROP OPERATOR 1 (int4, int4);
ALTER OPERATOR FAMILY alt_opf18 USING btree ADD
  OPERATOR 1 < (int4, int2) ,
  OPERATOR 2 <= (int4, int2) ,
  OPERATOR 3 = (int4, int2) ,
  OPERATOR 4 >= (int4, int2) ,
  OPERATOR 5 > (int4, int2) ,
  FUNCTION 1 btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf18 USING btree
  ADD FUNCTION 4 (int4, int2) btequalimage(oid);
ALTER OPERATOR FAMILY alt_opf18 USING btree
  ADD FUNCTION 6 (int4, int2) btint4skipsupport(internal);
ALTER OPERATOR FAMILY alt_opf18 USING btree DROP FUNCTION 2 (int4, int4);
DROP OPERATOR FAMILY alt_opf18 USING btree;
CREATE OPERATOR FAMILY alt_opf19 USING btree;
ALTER OPERATOR FAMILY alt_opf19 USING btree ADD FUNCTION 5 test_opclass_options_func(internal, text[], bool);
ALTER OPERATOR FAMILY alt_opf19 USING btree ADD FUNCTION 5 (int4) btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf19 USING btree ADD FUNCTION 5 (int4, int2) btint42cmp(int4, int2);
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
ALTER OPERATOR FAMILY alt_opf19 USING btree ADD FUNCTION 5 (int4) btint4sortsupport(internal);
ALTER OPERATOR FAMILY alt_opf19 USING btree DROP FUNCTION 5 (int4, int4);
DROP OPERATOR FAMILY alt_opf19 USING btree;
CREATE ACCESS METHOD gist2 TYPE INDEX HANDLER gisthandler;
CREATE ACCESS METHOD bogus TYPE INDEX HANDLER int4in;
CREATE ACCESS METHOD bogus TYPE INDEX HANDLER heap_tableam_handler;
-- Try to create gist2 index on fast_emp4000: fail because opclass doesn't exist
CREATE INDEX grect2ind2 ON fast_emp4000 USING gist2 (home_base);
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
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
select amname, amhandler, amtype from pg_am where oid >= 16384;
create table w (b box, i int4);
create index w_b on w using gist2 (b);
drop access method gist2;
drop access method gist2 cascade;
create access method gist2 type index handler gisthandler;
create access method gist2 type index handler gisthandler;
create access method h3 type table handler heap_tableam_handler;
create access method h4 type table handler gisthandler;
create access method h4 type index handler no_such;
create operator class c1 for type int4 using h3 as storage int4;
create operator class c1 for type int4 using nope as storage int4;
drop access method h3;
create operator class c1 for type int4 using btree as storage int8;
create operator class c1 for type int4 using gist as storage int8, storage int4;
create operator class c1 default for type int4 using btree as operator 1 <;
create operator class c1 for type int4 using btree family integer_ops as operator 1 =;
create operator class int4_ops for type int4 using btree family no_such as operator 1 =;
create operator class c1 for type int4 using btree as operator 1 + (int4, int4);
create operator class c1 for type int4 using btree as operator 1 + (none, int4);
create operator class c1 for type int4 using btree as function 5 (int8) btint4sortsupport(internal);
create operator class c1 for type int4 using btree as function 2 btint4cmp(int4, int4);
create operator class c1 for type int4 using btree as function 2 btint4out(internal);
create operator class c1 for type int4 using btree as function 3 btint4cmp(int4, int4);
create operator class c1 for type int4 using btree as function 4 btint4cmp(int4, int4);
create operator class c1 for type int4 using btree as function 6 btint4cmp(int4, int4);
create operator class c1 for type int4 using hash as function 2 hashint4(int4);
create operator class c1 for type int4 using hash as function 1 btint4cmp(int4, int4);
create type z as (a int4);
create function zc(z, z) returns int4 language sql as 'select 0';
create function zl(z, z) returns bool language sql as 'select false';
create operator <<<< (leftarg = z, rightarg = z, function = zl);
create operator class c1 default for type z using btree as operator 1 <<<<, function 1 zc(z, z), function 2 btint4sortsupport(internal), function 4 btequalimage(oid);
create operator class c1 for type z using btree as operator 1 <<<<;
create operator class c2 for type z using btree family c1 as function 3 (z, int4) in_range(int4, int4, int4, bool, bool);
create operator class c3 default for type z using btree as operator 2 <<<<;
alter operator family c1 using btree add function 1 (int4, int8) btint48cmp(int4, int8);
create operator class g1 for type int4 using gin as operator 1 = (int4, int4), function 1 btint4cmp(int4, int4), function 2 ginarrayextract(anyarray, internal, internal), storage int8;
alter operator family g1 using gin add function 3 (int4) ginqueryarrayextract(anyarray, internal, int2, internal, internal, internal, internal), operator 70 < (int4, int4);
alter operator family g1 using gin add function 8 (int4) btint4cmp(int4, int4);
create operator class s1 for type text using spgist as operator 1 =, function 1 spg_text_config(internal, internal), function 6 (text) btint4sortsupport(internal), function 7 btint4sortsupport(internal);
create operator class b1 for type int4 using brin as operator 1 =, function 1 brin_minmax_opcinfo(internal), function 11 btint4cmp(int4, int4);
create operator class b2 for type int4 using brin as function 16 brin_minmax_opcinfo(internal);
select nspname, opfname, amname, case when opfowner = 10 then 'super' else opfowner::regrole::text end from pg_opfamily o join pg_am m on opfmethod = m.oid join pg_namespace n on n.oid = opfnamespace where nspname like 'lane%' order by 1, 2;
select nspname, opcname, amname, case when opcowner = 10 then 'super' else opcowner::regrole::text end, opcfamily::text = '0', opcintype::regtype, opcdefault, opckeytype::regtype from pg_opclass o join pg_am m on opcmethod = m.oid join pg_namespace n on n.oid = opcnamespace where nspname like 'lane%' order by 1, 2;
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
drop operator class c1 using btree;
drop operator <<<< (z, z);
drop function zc(z, z);
drop operator family c1 using btree;
drop operator family c1 using btree cascade;
alter operator family b1 using brin drop function 1 (int4), operator 1 (int4);
drop type z cascade;
drop operator class g1 using gin;
select amoplefttype::regtype, amoprighttype::regtype, amopstrategy, amoppurpose, amopopr::regoperator, (select opfname from pg_opfamily f where f.oid = amopsortfamily) from pg_amop where oid >= 16384 order by 1, 2, 3;
select amproclefttype::regtype, amprocrighttype::regtype, amprocnum, amproc from pg_amproc where oid >= 16384 order by 1, 2, 3;
select * from (select pg_describe_object(classid, objid, objsubid) d, pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype from pg_depend where classid in ('pg_amop'::regclass, 'pg_amproc'::regclass, 'pg_opclass'::regclass, 'pg_opfamily'::regclass, 'pg_am'::regclass) and objid >= 16384) x order by d collate "C", r collate "C";
\as g_1
create operator class no for type int4 using btree as storage int4;
create operator family no using btree;
create access method no type index handler gisthandler;
