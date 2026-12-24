-- Outside a block: every statement cleans what it leaves.
create role lane030_r;
create role lane030_c createdb;
create tablespace lane030_s location '';
create tablespace lane030_s location 'relative';
create tablespace lane030_s location '/a''b';
create tablespace pg_mine location '/tmp/a';
create tablespace pg_default location '/tmp/a';
create tablespace lane030_s location '/tmp/a' with (nonsense = 1);
create tablespace lane030_s location '/tmp/a' with (random_page_cost = 'x');
\as lane030_r
create tablespace lane030_s location '';
drop tablespace pg_default;
alter tablespace pg_default rename to other;
alter tablespace pg_default set (seq_page_cost = 1);
\as
set allow_in_place_tablespaces = on;
create tablespace lane030_s owner lane030_r location '' with (random_page_cost = 1.5);
create tablespace lane030_s location '';
create tablespace lane030_t location '';
drop role lane030_r;
\spc lane030_s
alter tablespace lane030_s set (seq_page_cost = 2, random_page_cost = 3);
\spc lane030_s
alter tablespace lane030_s reset (random_page_cost, seq_page_cost);
\spc lane030_s
alter tablespace lane030_s set (nonsense = 3);
alter tablespace lane030_s reset (seq_page_cost = 3);
alter tablespace lane030_s rename to pg_other;
alter tablespace lane030_s rename to lane030_t;
alter tablespace lane030_s rename to lane030_u;
alter tablespace lane030_s set (seq_page_cost = 2);
alter tablespace lane030_u owner to lane030_c;
\spc lane030_u
alter tablespace lane030_u rename to lane030_s;
drop tablespace pg_default;
drop tablespace nospace;
drop tablespace if exists nospace;
create schema lane030;
create table lane030.a (i int primary key, t text) tablespace lane030_s;
create table lane030.p (i int) partition by list (i) tablespace lane030_s;
create table lane030.b (i int);
create index b_i on lane030.b (i) tablespace lane030_s;
drop tablespace lane030_s;
alter table all in tablespace nospace set tablespace pg_default;
alter table all in tablespace lane030_s set tablespace nospace;
alter table all in tablespace lane030_s set tablespace pg_global;
alter table all in tablespace lane030_s set tablespace lane030_s;
alter table all in tablespace lane030_s owned by lane030_r set tablespace lane030_t;
alter materialized view all in tablespace lane030_s set tablespace lane030_t;
alter table all in tablespace lane030_s set tablespace lane030_t nowait;
\in lane030.a
\in lane030.p
\in lane030.a_pkey
\in lane030.b_i
\as lane030_r
alter table all in tablespace lane030_s set tablespace lane030_t;
alter index all in tablespace lane030_s set tablespace pg_default;
\as
alter index all in tablespace lane030_s set tablespace pg_default;
\in lane030.b_i
drop tablespace lane030_s;
drop tablespace lane030_t;
alter table lane030.p set tablespace pg_default;
alter table all in tablespace lane030_t owned by current_user set tablespace pg_default;
drop schema lane030 cascade;
drop tablespace lane030_t;
drop role lane030_r, lane030_c;
