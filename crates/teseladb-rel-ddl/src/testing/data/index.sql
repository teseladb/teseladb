-- the columns, their classes and their order
create table t (a int, b text, c numeric(5,2), d int[], e varchar(10) collate "C", f point);
create index on t (a);
create index t_two on t (a desc, b nulls first, c desc nulls last);
create index t_text on t (b collate "C" text_pattern_ops, e) include (c, d);
create unique index t_uni on t (a, e) nulls not distinct where a > 3;
create index t_expr on t ((a + 1), abs(a), b);
create index on t (a, a);
create index on t ((a + 1), (a + 2));
create index t_hash on t using hash (b);
create index t_gin on t using gin (d);
create index t_brin on t using brin (a, c) with (pages_per_range = 4);
create index t_gist on t using rtree (f);
create index t_spg on t using spgist (b);
\rel t
\rel t_two
create index t_two on t (a);
create index if not exists t_two on t (a);
create index t on t (a);
create index e on t (zz);
create index e on t (a collate "C");
create index e on t (b collate "nope");
create index e on t (a text_ops);
create index e on t (a nope_ops);
create index e on t (a pg_catalog.nope_ops);
create index e on t (a nope.int4_ops);
create index e on t (f);
create index e on t using nope (a);
create index e on t using hash (a, b);
create unique index e on t using hash (a);
create index e on t using hash (a desc);
create index e on t using gin (d nulls first);
create index e on t using hash (a) include (b);
create index e on t (a) include ((a + 1));
create index e on t (a) include (b collate "C");
create index e on t (a) include (b text_ops);
create index e on t (a) include (b desc);
create index e on t (a) include (b nulls first);
create index e on t (ctid);
create index e on t ((ctid is null));
create index e on t (a) where ctid is null;
create index e on t ((random() > a));
create index e on t (a) where random() > a;
create index e on t (a) with (fillfactor = 5);
create index e on t (a) with (nope = 5);
create index e on t (a int4_ops (x = 1));
create index e on t (a) tablespace nope;
create index e on t (a) tablespace pg_global;
create index e on nope (a);
create index e on t_two (a);
create index e on pg_class (relname);
create index e on t (a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a,a);
create index "an index with a name that is far longer than the names can be, all of it" on t (a);
create table g (a int, v int generated always as (a + 1) virtual, w int generated always as (a + 1) stored);
create index e on g (v);
create index e on g ((v + 1));
create index g_w on g (w);
-- the constraints
create table k (a int primary key, b text unique, c int, unique (c, a) include (b), constraint k_named unique nulls not distinct (c));
\rel k
create table kd (a int primary key deferrable, b int, constraint kd_b unique (b) deferrable initially deferred);
\rel kd
create table kx (a int, b point, exclude using gist (b with ~=) where (a > 1), constraint kx_a exclude (a with =));
\rel kx
create table ke (a int, exclude (a with <));
create table ke (a int, exclude (a with <>));
create table ke (a int, exclude using gin (a with =));
create table ke (a int unique, v int generated always as (a + 1) virtual unique);
drop index k_pkey;
drop index t_two, t_text;
drop index if exists t_two;
\rel t
-- the partitions
create table p (a int, b int, c text) partition by range (a);
create table p1 partition of p for values from (0) to (10);
create index p1_own on p1 (b);
create table p2 (c text, b int, a int);
create index p_b on p (b);
create unique index p_a on p (a, b);
create index p_e on p ((b + a)) where a > 1;
\rel p
\rel p1
create table p3 partition of p for values from (10) to (20);
\rel p3
create unique index e on p (b);
create unique index e on p using hash (a);
create index concurrently e on p (b);
create index p_only on only p (c);
\rel p
drop index p3_b_idx;
drop index p_b;
\rel p1
create table pk (a int, b int, primary key (a), unique (b, a)) partition by list (a);
create table pk1 partition of pk for values in (1, 2) partition by hash (b);
create table pk (a int primary key, b int) partition by list (b);
create table pf (a int, b int, primary key (a)) partition by list (a);
create table pf1 partition of pf for values in (1);
create table pf11 partition of pf for values in (2);
\rel pf
\rel pf1
create table px (a int, b int, exclude (a with =, b with =)) partition by list (a);
create table px1 partition of px for values in (1);
\rel px1
create table pe (a int, b int) partition by list ((a + 1));
create unique index e on pe (a);
drop table p;
drop table pf1;
\rel pf
create table nn (a int not null, b int);
create unique index nn_a on nn (a) nulls not distinct;
alter table nn add primary key using index nn_a;
alter table nn add constraint nn_u unique using index nn_a;
\rel nn
create index nn_text on nn ((b || ' sec'));
create index nn_now on nn ((b || now()::text));
