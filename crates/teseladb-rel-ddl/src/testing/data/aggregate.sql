\role g_a
grant usage, create on schema lane to g_a;
CREATE AGGREGATE newavg (
   sfunc = int4_avg_accum, basetype = int4, stype = _int8,
   finalfunc = int8_avg,
   initcond1 = '{0,0}'
);
COMMENT ON AGGREGATE newavg_wrong (int4) IS 'an agg comment';
COMMENT ON AGGREGATE newavg (int4) IS 'an agg comment';
COMMENT ON AGGREGATE newavg (int4) IS NULL;
CREATE AGGREGATE newsum (
   sfunc1 = int4pl, basetype = int4, stype1 = int4,
   initcond1 = '0'
);
CREATE AGGREGATE newcnt (*) (
   sfunc = int8inc, stype = int8,
   initcond = '0', parallel = safe
);
CREATE AGGREGATE oldcnt (
   sfunc = int8inc, basetype = 'ANY', stype = int8,
   initcond = '0'
);
CREATE AGGREGATE newcnt ("any") (
   sfunc = int8inc_any, stype = int8,
   support = int8inc_support,
   initcond = '0'
);
COMMENT ON AGGREGATE nosuchagg (*) IS 'should fail';
COMMENT ON AGGREGATE newcnt (*) IS 'an agg(*) comment';
COMMENT ON AGGREGATE newcnt ("any") IS 'an agg(any) comment';
create function sum3(int8,int8,int8) returns int8 as
'select $1 + $2 + $3' language sql strict immutable;
create aggregate sum2(int8,int8) (
   sfunc = sum3, stype = int8,
   initcond = '0'
);
create type aggtype as (a integer, b integer, c text);
create function aggf_trans(aggtype[],integer,integer,text) returns aggtype[]
as 'select array_append($1,ROW($2,$3,$4)::aggtype)'
language sql strict immutable;
create function aggfns_trans(aggtype[],integer,integer,text) returns aggtype[]
as 'select array_append($1,ROW($2,$3,$4)::aggtype)'
language sql immutable;
create aggregate aggfstr(integer,integer,text) (
   sfunc = aggf_trans, stype = aggtype[],
   initcond = '{}'
);
create aggregate aggfns(integer,integer,text) (
   sfunc = aggfns_trans, stype = aggtype[], sspace = 10000,
   initcond = '{}'
);
create function least_accum(int8, int8) returns int8 language sql as
  'select least($1, $2)';
create aggregate least_agg(int4) (
  stype = int8, sfunc = least_accum
);
drop function least_accum(int8, int8);
create function least_accum(anycompatible, anycompatible)
returns anycompatible language sql as
  'select least($1, $2)';
create aggregate least_agg(int4) (
  stype = int8, sfunc = least_accum
);
create aggregate least_agg(int8) (
  stype = int8, sfunc = least_accum
);
drop function least_accum(anycompatible, anycompatible) cascade;
create function least_accum(anyelement, variadic anyarray)
returns anyelement language sql as
  'select least($1, min($2[i])) from generate_subscripts($2,1) g(i)';
create aggregate least_agg(variadic items anyarray) (
  stype = anyelement, sfunc = least_accum
);
create function cleast_accum(anycompatible, variadic anycompatiblearray)
returns anycompatible language sql as
  'select least($1, min($2[i])) from generate_subscripts($2,1) g(i)';
create aggregate cleast_agg(variadic items anycompatiblearray) (
  stype = anycompatible, sfunc = cleast_accum
);
create aggregate my_percentile_disc(float8 ORDER BY anyelement) (
  stype = internal,
  sfunc = ordered_set_transition,
  finalfunc = percentile_disc_final,
  finalfunc_extra = true,
  finalfunc_modify = read_write
);
create aggregate my_rank(VARIADIC "any" ORDER BY VARIADIC "any") (
  stype = internal,
  sfunc = ordered_set_transition_multi,
  finalfunc = rank_final,
  finalfunc_extra = true,
  hypothetical
);
alter aggregate my_percentile_disc(float8 ORDER BY anyelement)
  rename to test_percentile_disc;
alter aggregate my_rank(VARIADIC "any" ORDER BY VARIADIC "any")
  rename to test_rank;
CREATE AGGREGATE sumdouble (float8)
(
    stype = float8,
    sfunc = float8pl,
    mstype = float8,
    msfunc = float8pl,
    minvfunc = float8mi
);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	serialfunc = numeric_avg_serialize
);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	serialfunc = numeric_avg_deserialize,
	deserialfunc = numeric_avg_deserialize
);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	serialfunc = numeric_avg_serialize,
	deserialfunc = numeric_avg_serialize
);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	serialfunc = numeric_avg_serialize,
	deserialfunc = numeric_avg_deserialize,
	combinefunc = int4larger
);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	finalfunc = numeric_avg,
	serialfunc = numeric_avg_serialize,
	deserialfunc = numeric_avg_deserialize,
	combinefunc = numeric_avg_combine,
	finalfunc_modify = shareable  
);
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
DROP AGGREGATE myavg (numeric);
CREATE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	finalfunc = numeric_avg
);
CREATE OR REPLACE AGGREGATE myavg (numeric)
(
	stype = internal,
	sfunc = numeric_avg_accum,
	finalfunc = numeric_avg,
	serialfunc = numeric_avg_serialize,
	deserialfunc = numeric_avg_deserialize,
	combinefunc = numeric_avg_combine,
	finalfunc_modify = shareable  
);
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
CREATE OR REPLACE AGGREGATE myavg (numeric)
(
	stype = numeric,
	sfunc = numeric_add
);
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
CREATE OR REPLACE AGGREGATE myavg (numeric)
(
	stype = numeric,
	sfunc = numeric_add,
	finalfunc = numeric_out
);
CREATE OR REPLACE AGGREGATE myavg (order by numeric)
(
	stype = numeric,
	sfunc = numeric_add
);
create function sum4(int8,int8,int8,int8) returns int8 as
'select $1 + $2 + $3 + $4' language sql strict immutable;
CREATE OR REPLACE AGGREGATE sum3 (int8,int8,int8)
(
	stype = int8,
	sfunc = sum4
);
drop function sum4(int8,int8,int8,int8);
DROP AGGREGATE myavg (numeric);
CREATE AGGREGATE mysum (int)
(
	stype = int,
	sfunc = int4pl,
	parallel = pear
);
CREATE FUNCTION float8mi_n(float8, float8) RETURNS float8 AS
$$ SELECT $1 - $2; $$
LANGUAGE SQL;
CREATE AGGREGATE invalidsumdouble (float8)
(
    stype = float8,
    sfunc = float8pl,
    mstype = float8,
    msfunc = float8pl,
    minvfunc = float8mi_n
);
CREATE FUNCTION float8mi_int(float8, float8) RETURNS int AS
$$ SELECT CAST($1 - $2 AS INT); $$
LANGUAGE SQL;
CREATE AGGREGATE wrongreturntype (float8)
(
    stype = float8,
    sfunc = float8pl,
    mstype = float8,
    msfunc = float8pl,
    minvfunc = float8mi_int
);
CREATE AGGREGATE case_agg ( 
	"Sfunc1" = int4pl,
	"Basetype" = int4,
	"Stype1" = int4,
	"Initcond1" = '0',
	"Parallel" = safe
);
CREATE AGGREGATE case_agg(float8)
(
	"Stype" = internal,
	"Sfunc" = ordered_set_transition,
	"Finalfunc" = percentile_disc_final,
	"Finalfunc_extra" = true,
	"Finalfunc_modify" = read_write,
	"Parallel" = safe
);
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
select pg_describe_object(classid, objid, 0), pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_proc'::regclass and objid in (select aggfnoid from pg_aggregate) order by 1, 2;
create aggregate x1 (int4) (sfunc = int4pl);
create aggregate x2 (int4) (stype = int4);
create aggregate x3 (int4) (stype = int4, sfunc = int4pl, mstype = int4);
create aggregate x4 (int4) (stype = int4, sfunc = int4pl, mstype = int4, msfunc = int4pl);
create aggregate x5 (int4) (stype = int4, sfunc = int4pl, msfunc = int4pl);
create aggregate x6 (int4) (stype = int4, sfunc = int4pl, minvfunc = int4mi);
create aggregate x7 (int4) (stype = int4, sfunc = int4pl, mfinalfunc = int4abs);
create aggregate x8 (int4) (stype = int4, sfunc = int4pl, msspace = 4);
create aggregate x9 (int4) (stype = int4, sfunc = int4pl, minitcond = '1');
create aggregate x10 (int4) (stype = int4, sfunc = int4pl, basetype = int4);
create aggregate x11 (int4) (stype = int4, sfunc = int4pl, hypothetical);
create aggregate x12 (int4) (stype = int4, sfunc = int4pl, nope = 3);
create aggregate x13 (int4) (stype = int4, sfunc = int4pl, finalfunc_modify = nope);
create aggregate x14 (int4) (stype = int4, sfunc = int4pl, initcond = 'x');
create aggregate x15 (int4) (stype = int4, sfunc = int4pl, mstype = int4, msfunc = int4pl, minvfunc = int4mi, minitcond = 'x');
create aggregate x16 (int4) (stype = internal, sfunc = int4pl);
create aggregate x17 (int4) (stype = cstring, sfunc = int4pl);
create aggregate x18 (int4) (stype = record, sfunc = int4pl);
create aggregate x19 (int4) (stype = int4, sfunc = int4pl, serialfunc = int4abs, deserialfunc = int4abs);
create aggregate x20 (int4) (stype = anyelement, sfunc = int4pl);
create aggregate x21 (int4) (stype = int8, sfunc = int4pl);
create aggregate x22 (int4) (stype = int4, sfunc = nope);
create aggregate x23 (int4) (stype = int4, sfunc = generate_series);
create aggregate x24 (int4) (stype = nope, sfunc = int4pl);
create aggregate x25 (int4) (stype = _int4, sfunc = array_append, sspace = 'x');
create aggregate x26 (int4) (stype = int4, sfunc = int4pl, combinefunc = int4eq);
create aggregate x27 (int4) (stype = int4, sfunc = int4pl, combinefunc = int48pl);
create aggregate x28 (int4) (stype = int4, sfunc = int4pl, sortop = <);
create aggregate x29 (int4) (stype = int4, sfunc = int4pl, sortop = <<>>);
create aggregate x30 (int4) (stype = int4, sfunc = int4pl, support = int4abs);
create aggregate x31 (int4) (stype = int4, sfunc = int4pl, support = int8inc_support);
create aggregate x32 (int4) (stype = int4, sfunc = int4pl, mstype = int4, msfunc = int4pl, minvfunc = int4mi, mfinalfunc = int4out);
create aggregate x33 (int4) (stype = int4, sfunc = int4pl, mstype = int4, msfunc = int4pl, minvfunc = int4mi, mfinalfunc = int4abs, mfinalfunc_extra);
create aggregate x34 (int4) (stype = int4, sfunc = int4pl, finalfunc = int4abs, finalfunc_extra);
create aggregate x35 (int4) (stype = int4, sfunc = int4pl, mstype = int4, msfunc = int4pl, minvfunc = int4mi, msspace = 12, minitcond = '3', mfinalfunc_modify = shareable, parallel = restricted);
create aggregate x36 (int4) (stype = float8, sfunc = int4pl);
create aggregate x37 (int4) (stype = numeric, sfunc = numeric_add);
create aggregate y1 (sfunc = int4pl, stype = int4);
create aggregate y2 (basetype = 'any', sfunc = int4um, stype = int4, initcond = 3);
create aggregate y3 (variadic int4[] order by int4) (stype = internal, sfunc = ordered_set_transition);
create aggregate y4 (int4 order by text) (stype = internal, sfunc = ordered_set_transition, hypothetical);
create aggregate y5 (int4 order by int4) (stype = int4, sfunc = int4pl);
create aggregate y6 ("any") (stype = int8, sfunc = int8inc, initcond = 0);
create aggregate y7 (variadic "any") (stype = int8, sfunc = int8inc_any, initcond = 0);
create aggregate y8 (a int4, b int4) (stype = int8, sfunc = sum3);
create aggregate y9 (out a int4) (stype = int4, sfunc = int4pl);
create aggregate y10 (a int4 default 3) (stype = int4, sfunc = int4pl);
create or replace aggregate y5 (int4, int4) (stype = int4, sfunc = int4pl);
create or replace aggregate y5 (int4 order by int4) (stype = int4, sfunc = int4pl, initcond = 7);
create aggregate y5 (int4 order by int4) (stype = int4, sfunc = int4pl);
create function fx(int4, int4) returns int4 language sql as 'select 1';
revoke execute on function fx(int4, int4) from public;
create type op_e as enum ('new');
create function fe(op_e, op_e) returns op_e language sql as 'select $1';
revoke usage on type op_e from public;
\as g_a
create aggregate z1 (int4) (stype = int4, sfunc = fx);
create aggregate z2 (op_e) (stype = op_e, sfunc = fe);
create aggregate z3 (numeric) (stype = internal, sfunc = numeric_avg_accum);
create aggregate z4 (int4) (stype = int4, sfunc = int4pl, support = int8inc_support);
create aggregate z5 (int4) (stype = int4, sfunc = int4pl);
create aggregate pg_catalog.z6 (int4) (stype = int4, sfunc = int4pl);
\as
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
select pg_describe_object(classid, objid, 0), pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_proc'::regclass and objid in (select aggfnoid from pg_aggregate) order by 1, 2;
drop function float8mi_n(float8, float8);
drop function aggf_trans(aggtype[], integer, integer, text);
drop aggregate aggfstr(integer, integer, text), y5 (int4 order by int4);
select proname, prokind, proparallel, prorettype::regtype, proargtypes::regtype[], proallargtypes::regtype[], proargmodes, proargnames, provariadic::regtype, prosupport::text, prosrc, procost, provolatile, proisstrict, a.aggkind, a.aggnumdirectargs, a.aggtransfn::text, a.aggfinalfn::text, a.aggcombinefn::text, a.aggserialfn::text, a.aggdeserialfn::text, a.aggmtransfn::text, a.aggminvtransfn::text, a.aggmfinalfn::text, a.aggfinalextra, a.aggmfinalextra, a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop::regoper::text, a.aggtranstype::regtype, a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, a.aggminitval from pg_proc p join pg_aggregate a on a.aggfnoid = p.oid where pronamespace = 'lane'::regnamespace order by proname, 5;
