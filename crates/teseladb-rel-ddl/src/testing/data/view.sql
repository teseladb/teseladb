create table t (a int, b varchar(5), c text collate "C");
create view v as select a, b, c from t;
\rel v
create view v as select a from t;
create or replace view v as select a from t;
create or replace view v as select a, b as x, c from t;
create or replace view v as select a, c as b, c from t;
create or replace view v as select a, b, b as c from t;
create or replace view v as select a, b, c collate "POSIX" as c from t;
create or replace view v with (security_barrier) as select a, b, c, a + 1 as d, c as e from t;
\rel v
create or replace view t as select a from t;
create view w (x, y) as select a, b, c from t;
\rel w
create view e (x, y, z) as select a, b from t;
create view e as select a, a from t;
create unlogged view e as select a from t;
create view e with (nope) as select a from t;
create view e with (check_option = nope) as select a from t;
create view e with (check_option = local) as select a from t;
create view f as select a from t with cascaded check option;
\rel e
\rel f
create temp table tt (a int);
create view vt as select a from tt;
\rel vt
create temp view vt2 as select a from t;
create or replace temp view vt2 as select a, b from t;
create view lane.x as select a from tt;
drop table t;
drop table v;
drop view v;
drop view v;
drop table t cascade;
