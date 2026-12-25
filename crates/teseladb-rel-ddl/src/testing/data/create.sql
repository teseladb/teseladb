create table a (x int not null default 1, y text collate "C" check (y > 'a'), z numeric(5,2));
\rel a
create table b (z numeric(5,2) default 3, w int) inherits (a);
\rel a
\rel b
create table e1 () inherits (a, a);
create table e2 (x int8) inherits (a);
create table e3 (y text collate "POSIX") inherits (a);
create table e4 (x int, x int);
create table c1 (x int default 1);
create table c2 (x int default 2);
create table c3 () inherits (c1, c2);
create table c4 (x int default 3) inherits (c1, c2);
\rel c4
create table c5 () inherits (c1, a);
\rel c5
create table g1 (p int, q int generated always as (p + 1) stored);
\rel g1
create table g2 (q int default 3) inherits (g1);
create table g3 (p int generated always as (1) stored) inherits (g1);
create table g4 (q int generated always as (p + 2) virtual) inherits (g1);
create table g5 (q int generated always as (p + 2) stored) inherits (g1);
\rel g5
create table g6 (q int not null) inherits (g1);
\rel g6
create table k1 (n int, constraint pos check (n > 0));
create table k2 (n int, constraint pos check (n > 1));
create table k3 () inherits (k1, k2);
create table k4 (constraint pos check (n > 0)) inherits (k1);
\rel k4
create table k5 (constraint pos check (n > 5)) inherits (k1);
create table k6 (constraint named not null n) inherits (k1);
\rel k6
create temp table t1 (n int);
\rel t1
create table t2 () inherits (t1);
create temp table t3 () inherits (t1);
\rel t3
create temp table t4 (n int) on commit drop;
create table o1 (n int) on commit drop;
create table s1 (n int) with (fillfactor = 5);
create table s2 (n int) with (toast.fillfactor = 50);
create table s3 (n int) with (fillfactor = 50, toast.autovacuum_enabled = false);
\rel s3
create table m1 (n int) using btree;
create table m2 (n int) using nothing;
create table sp1 (n int) tablespace nothing;
create table sp2 (n int) tablespace pg_global;
create table st1 (n int storage external);
create table st2 (n text storage odd);
create table st3 (n int compression pglz);
create table st4 (n text compression odd);
create table st5 (n text storage main compression pglz, m text storage default);
\rel st5
create table st6 (n setof int);
create sequence q;
create table st7 () inherits (q);
create unlogged table u1 (n int[], m int[][3]);
\rel u1
create table a (n int);
create table s8 (n record);
create table s9 ();
\rel s9
create table s10 (n a, m b);
\rel s10
create table s11 (xmin int);
create table nowhere.s13 (n int);
create table w2 (n int) with (oids);
create table w3 (n int) with (oids = false);
create table w4 (n int) with (other.fillfactor = 70);
truncate a, c1;
truncate q;
truncate only b, a;
truncate nothing;
create table gen (a int, v text generated always as (a || ' sec') virtual, w text generated always as (a || ' sec') stored);
\rel gen
create table gen_changes (a int, v text generated always as (a || now()::text) virtual);
