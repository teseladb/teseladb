\role g_a
create table t (a int, b text);
create index t_a on t (a);
create view v as select a from t;
create sequence q;
create type mood as enum ('sad');
create domain pos as int constraint up check (value > 0);
alter table t add constraint few check (a < 10);
create function f(int) returns int language sql as 'select $1';
comment on table t is 'the table';
comment on column t.a is 'the column';
comment on column v.a is 'of a view';
comment on index t_a is 'the index';
comment on sequence q is 'the sequence';
comment on type mood is 'the type';
comment on domain pos is 'the domain';
comment on constraint few on t is 'the check';
comment on constraint up on domain pos is 'of a domain';
comment on function f(int) is 'the function';
comment on schema lane is 'the schema';
comment on role g_a is 'the role';
comment on tablespace pg_default is 'the tablespace';
comment on database nope is 'none';
comment on operator + (int4, int4) is 'the operator';
comment on cast (int4 as int8) is 'the cast';
comment on access method btree is 'the method';
comment on language sql is 'the language';
comment on table t is 'the table again';
comment on table nope is 'none';
comment on column t.nope is 'none';
comment on column t_a.a is 'none';
comment on view t is 'none';
comment on table v is 'none';
comment on type nope is 'none';
comment on constraint nope on t is 'none';
comment on function g(int) is 'none';
comment on role nope is 'none';
select objsubid, description from pg_description where objoid = 't'::regclass order by 1;
select objsubid, description from pg_description where objoid = 'v'::regclass order by 1;
select description from pg_description where classoid in ('pg_constraint'::regclass, 'pg_type'::regclass) and description like 'the %' or description like 'of a domain' order by 1;
select description from pg_shdescription where description in ('the role', 'the tablespace') order by 1;
comment on column t.a is '';
comment on table t is null;
comment on role g_a is null;
select objsubid, description from pg_description where objoid = 't'::regclass order by 1;
select description from pg_shdescription where description in ('the role', 'the tablespace') order by 1;
grant usage on schema lane to g_a;
\as g_a
comment on table t is 'not mine';
comment on column t.a is 'not mine';
comment on type mood is 'not mine';
comment on role g_a is 'mine';
\as
security label on table t is 'secret';
security label for 'dummy' on table t is 'secret';
create rule log as on insert to t do also insert into t values (new.a + 1, 'more');
create rule log as on insert to t do nothing;
create or replace rule log as on insert to t do nothing;
create rule guard as on update to t where old.a > new.a do instead nothing;
create rule gone as on delete to v do instead delete from t where a = old.a;
create rule "_RETURN" as on update to t do nothing;
create rule bad as on select to t do instead select 1;
create rule bad as on insert to nope do nothing;
create rule bad as on insert to q do nothing;
create rule bad as on insert to t do nothing;
comment on rule guard on t is 'the rule';
alter rule guard on t rename to watch;
alter rule guard on t rename to other;
alter rule watch on t rename to bad;
alter rule watch on t rename to "_RETURN";
alter rule "_RETURN" on v rename to other;
alter rule watch on q rename to other;
select rulename, ev_type, is_instead, ev_enabled, (select relname from pg_class c where c.oid = ev_class) from pg_rewrite where ev_class in ('t'::regclass, 'v'::regclass) order by ev_class, rulename;
select objsubid, description from pg_description where classoid = 'pg_rewrite'::regclass and description = 'the rule';
\rel t
\rel v
drop rule watch on t;
drop rule watch on t;
drop rule if exists watch on t;
drop rule "_RETURN" on v;
create policy p on t for select to g_a using (a > 0);
comment on policy p on t is 'the policy';
alter policy p on t rename to p2;
drop policy p2 on t;
\as g_a
create rule mine as on insert to t do nothing;
alter rule bad on t rename to mine;
\as

-- What the name of a type goes through is not there.
create table mt (a int);
drop type if exists no_such_schema.foo;
drop domain if exists no_such_schema.foo;
drop aggregate if exists foo(no_such_schema.t);
drop cast if exists (integer as no_such_schema.bar);
drop function if exists foo(no_such_schema.t);
drop operator if exists # (none, no_such_schema.t);
drop function if exists foo(no_such.a%type);
drop function if exists foo(no_such_schema.t.a%type);
drop function if exists foo(mt.b%type);
drop type no_such_schema.foo;

-- A column that was dropped is no error for who asks about its privileges.
create table dropped (f1 int, f2 int);
alter table dropped drop column f2;
select has_column_privilege('dropped', 'f2', 'select');
select has_column_privilege('dropped', '........pg.dropped.2........', 'select') is null;
-- The messages about an index are written as those of its owner, with a safe path.
create domain usable as int;
revoke usage on domain usable from public;
\role outsider
grant all on schema lane to outsider;
\as outsider
create table of_outsider (a int);
create index on of_outsider ((a::usable));
\as
-- What a publication leaves out.
create table left_out (a int);
create publication but_one for all tables except (table left_out);
select * from pg_identify_object_as_address('pg_publication_rel'::regclass, (select oid from pg_publication_rel where prrelid = 'left_out'::regclass), 0);
select (pg_identify_object(classid, objid, objsubid)).* from pg_get_object_address('publication excluded relation', '{lane,left_out}', '{but_one}');
select pg_get_object_address('publication excluded relation', '{left_out}', '{}');
-- The columns of what a function gives have the collations of their types.
select a = a from pg_identify_object('pg_class'::regclass, 'pg_class'::regclass, 0) a;
