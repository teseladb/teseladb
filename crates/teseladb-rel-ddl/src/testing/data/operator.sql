\role g_a
grant usage, create on schema lane to g_a;
CREATE OPERATOR ## (
   leftarg = path,
   rightarg = path,
   function = path_inter,
   commutator = ##
);
CREATE OPERATOR @#@ (
   rightarg = int8,		
   procedure = factorial
);
CREATE OPERATOR #%# (
   leftarg = int8,		
   procedure = factorial
);
DROP OPERATOR ###### (NONE, int4);
DROP OPERATOR ###### (int4, NONE);
DROP OPERATOR ###### (int4, int8);
CREATE OPERATOR => (
   rightarg = int8,
   procedure = factorial
);
CREATE OPERATOR !=- (
   rightarg = int8,
   procedure = factorial
);
-- postfix operators don't work anymore
SELECT 10 !=-;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR #*# (
   leftarg = SETOF int8,
   procedure = factorial
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR #*# (
   rightarg = SETOF int8,
   procedure = factorial
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR #@%# (
   rightarg = int8,
   procedure = factorial,
   invalid_att = int8
);
CREATE OPERATOR #@%# (
   procedure = factorial
);
CREATE OPERATOR #@%# (
   rightarg = int8
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = ===
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = ===!!!
);
CREATE OPERATOR ===!!! (
    leftarg = integer,
    rightarg = integer,
    procedure = int4ne,
    negator = ===!!!
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = <<
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = ===!!!
);
CREATE OPERATOR ===!!! (
    leftarg = integer,
    rightarg = integer,
    procedure = int4pl
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <<
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = ===!!!
);
CREATE OPERATOR ===!!! (
    leftarg = integer,
    rightarg = integer,
    procedure = int4pl
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
-- test that we can't use part of an existing commutator or negator pair
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = =
);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <>
);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = ===!!!
);
CREATE OPERATOR ===!!! (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    commutator = <<
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR === (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = ===!!!
);
CREATE OPERATOR ===!!! (
    leftarg = integer,
    rightarg = integer,
    procedure = int4eq,
    negator = <<
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator if exists === (int4, int4);
drop operator if exists ===!!! (int4, int4);
CREATE OPERATOR ===
(
	"Leftarg" = box,
	"Rightarg" = box,
	"Procedure" = area_equal_function,
	"Commutator" = ===,
	"Negator" = !==,
	"Restrict" = area_restriction_function,
	"Join" = area_join_function,
	"Hashes",
	"Merges"
);
create function fn_op2(boolean, boolean) returns boolean language sql immutable as 'select null::boolean';
CREATE OPERATOR ===== (
    LEFTARG = boolean,
    RIGHTARG = boolean,
    PROCEDURE = fn_op2,
    COMMUTATOR = =====,
    NEGATOR = !====,
    RESTRICT = contsel,
    JOIN = contjoinsel,
    SORT1, SORT2, LTCMP, GTCMP, HASHES, MERGES
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
CREATE OPERATOR !==== (
    LEFTARG = boolean,
    RIGHTARG = boolean,
    PROCEDURE = fn_op2,
    COMMUTATOR = !====
);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
create operator !==== (leftarg = boolean, rightarg = boolean, function = fn_op2);
create type op_e as enum ('new');
create function fe(op_e, int8) returns int8 language sql as 'select 1::int8';
create function fr(int8, int8) returns op_e language sql as 'select null::op_e';
create function fx(int8, int8) returns int8 language sql as 'select 1::int8';
revoke usage on type op_e from public;
revoke execute on function fx(int8, int8) from public;
\as g_a
create operator #*# (leftarg = op_e, rightarg = int8, function = fe);
create operator #*# (leftarg = int8, rightarg = int8, function = fr);
create operator #*# (leftarg = int8, rightarg = int8, function = fx);
create operator pg_catalog.#*# (leftarg = int4, rightarg = int4, function = int4pl);
create operator #*# (leftarg = int4, rightarg = int4, function = int4eq, commutator = =====);
create operator #*# (leftarg = bool, rightarg = bool, function = booleq, negator = =====);
create operator #*# (leftarg = int4, rightarg = int4, function = int4eq, negator = #/#, commutator = #/#, restrict = eqsel, join = eqjoinsel);
\as
create operator #/# (leftarg = int4, rightarg = int4, function = int4eq);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator #*# (int4, int4);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
drop operator #/# (int4, int4), ===== (bool, bool);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
create operator #* (leftarg = int4, rightarg = int4, function = int4pl, commutator = #*);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
create operator #+ (leftarg = int4, rightarg = int4, function = int4pl);
create operator +- (leftarg = int4, rightarg = int4, function = int4pl);
create operator #% (rightarg = int4, function = int4um, commutator = #%);
create operator #% (rightarg = int4, function = int4um, join = eqjoinsel);
create operator #% (rightarg = int4, function = int4um, merges);
create operator #% (rightarg = int4, function = int4um, hashes);
create operator #% (leftarg = int4, rightarg = int4, function = int4pl, restrict = eqsel);
create operator #% (leftarg = int4, rightarg = int4, function = int4pl, join = eqjoinsel);
create operator #% (leftarg = int4, rightarg = int4, function = int4pl, hashes);
create operator #% (leftarg = int4, rightarg = int4, function = int4eq, restrict = int4pl);
create operator #% (leftarg = nope, rightarg = int4, function = int4eq);
create operator #% (leftarg = int4, rightarg = int4, function = int4eq, hashes = 7);
CREATE FUNCTION alter_op_test_fn(boolean, boolean)
RETURNS boolean AS $$ SELECT NULL::BOOLEAN; $$ LANGUAGE sql IMMUTABLE;
CREATE FUNCTION customcontsel(internal, oid, internal, integer)
RETURNS float8 AS 'contsel' LANGUAGE internal STABLE STRICT;
CREATE OPERATOR === (
    LEFTARG = boolean,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn,
    COMMUTATOR = ===,
    NEGATOR = !==,
    RESTRICT = customcontsel,
    JOIN = contjoinsel,
    HASHES, MERGES
);
select pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_operator'::regclass and objid = (select oid from pg_operator where oprname = '===' and oprleft = 16) order by 1;
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = NONE);
ALTER OPERATOR === (boolean, boolean) SET (JOIN = NONE);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_operator'::regclass and objid = (select oid from pg_operator where oprname = '===' and oprleft = 16) order by 1;
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = contsel);
ALTER OPERATOR === (boolean, boolean) SET (JOIN = contjoinsel);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_operator'::regclass and objid = (select oid from pg_operator where oprname = '===' and oprleft = 16) order by 1;
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = NONE, JOIN = NONE);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_operator'::regclass and objid = (select oid from pg_operator where oprname = '===' and oprleft = 16) order by 1;
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = customcontsel, JOIN = contjoinsel);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select pg_describe_object(refclassid, refobjid, refobjsubid), deptype from pg_depend where classid = 'pg_operator'::regclass and objid = (select oid from pg_operator where oprname = '===' and oprleft = 16) order by 1;
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = non_existent_func);
ALTER OPERATOR === (boolean, boolean) SET (JOIN = non_existent_func);
ALTER OPERATOR & (bit, bit) SET ("Restrict" = _int_contsel, "Join" = _int_contjoinsel);
\as g_a
ALTER OPERATOR === (boolean, boolean) SET (RESTRICT = NONE);
\as
CREATE FUNCTION alter_op_test_fn_bool_real(boolean, real)
RETURNS boolean AS $$ SELECT NULL::BOOLEAN; $$ LANGUAGE sql IMMUTABLE;
CREATE FUNCTION alter_op_test_fn_real_bool(real, boolean)
RETURNS boolean AS $$ SELECT NULL::BOOLEAN; $$ LANGUAGE sql IMMUTABLE;
CREATE OPERATOR === (
    LEFTARG = boolean,
    RIGHTARG = real,
    PROCEDURE = alter_op_test_fn_bool_real
);
CREATE OPERATOR ==== (
    LEFTARG = real,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn_real_bool
);
CREATE OPERATOR !==== (
    LEFTARG = boolean,
    RIGHTARG = real,
    PROCEDURE = alter_op_test_fn_bool_real
);
ALTER OPERATOR === (boolean, real) SET (MERGES = false);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (HASHES = false);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (MERGES);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (HASHES);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (COMMUTATOR = ====);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (NEGATOR = ===);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (NEGATOR = !====);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (NEGATOR = !====);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (COMMUTATOR = ====);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (MERGES);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (HASHES);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
CREATE OPERATOR @= (
    LEFTARG = real,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn_real_bool
);
CREATE OPERATOR @!= (
    LEFTARG = boolean,
    RIGHTARG = real,
    PROCEDURE = alter_op_test_fn_bool_real
);
ALTER OPERATOR === (boolean, real) SET (COMMUTATOR = @=);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (NEGATOR = @!=);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (MERGES = false);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR === (boolean, real) SET (HASHES = false);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR @=(real, boolean) SET (COMMUTATOR = ===);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
ALTER OPERATOR @!=(boolean, real) SET (NEGATOR = ===);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
-- Check that a commutator can't be installed if it has the wrong result type
CREATE FUNCTION alter_op_test_fn_real_bool_int(real, boolean)
RETURNS integer AS $$ SELECT NULL::INTEGER; $$ LANGUAGE sql IMMUTABLE;
CREATE OPERATOR @=@ (
    LEFTARG = real,
    RIGHTARG = boolean,
    PROCEDURE = alter_op_test_fn_real_bool_int
);
ALTER OPERATOR @!=(boolean, real) SET (COMMUTATOR = @=@);
select oprname, oprkind, oprcanmerge, oprcanhash, oprleft::regtype, oprright::regtype, oprresult::regtype, (select oprname from pg_operator c where c.oid = o.oprcom), (select oprname from pg_operator c where c.oid = o.oprnegate), oprcode, oprrest, oprjoin from pg_operator o where oprnamespace = 'lane'::regnamespace order by oprname, 5, 6;
DROP OPERATOR === (boolean, boolean);
DROP OPERATOR === (boolean, real);
DROP OPERATOR ==== (real, boolean);
DROP OPERATOR !==== (boolean, real);
DROP OPERATOR @= (real, boolean);
DROP OPERATOR @!= (boolean, real);
DROP OPERATOR @=@ (real, boolean);
DROP FUNCTION customcontsel(internal, oid, internal, integer);
DROP FUNCTION alter_op_test_fn(boolean, boolean);
DROP FUNCTION alter_op_test_fn_bool_real(boolean, real);
DROP FUNCTION alter_op_test_fn_real_bool(real, boolean);
DROP FUNCTION alter_op_test_fn_real_bool_int(real, boolean);
