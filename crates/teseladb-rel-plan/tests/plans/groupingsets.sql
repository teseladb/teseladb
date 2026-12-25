select v, count(*) from small group by rollup (v)
%%
select a, big_id, count(*) from mid group by rollup (a, big_id)
%%
select a, big_id, count(*) from mid group by cube (a, big_id)
%%
select a, big_id, count(*) from mid group by grouping sets ((a), (big_id))
%%
select a, big_id, count(*) from mid group by grouping sets ((a), (big_id), ())
%%
select a, big_id, id, sum(id) from mid group by grouping sets ((a, big_id), (big_id, id), (a), ())
%%
select a, count(*) from mid group by grouping sets (a, ())
%%
select count(*) from mid group by ()
%%
select count(*), sum(id) from mid group by grouping sets ((), ())
%%
select a, count(*) from mid group by grouping sets ((a), (a))
%%
select count(*) from mid group by grouping sets (())
%%
select a, big_id, grouping(a, big_id), count(*) from mid group by cube (a, big_id) order by a, big_id
%%
select a, big_id, grouping(a), grouping(big_id) from mid group by rollup (a, big_id) having grouping(a) = 0
%%
select a, count(*) from mid group by rollup (a) having a > 3
%%
select a, count(*) from mid group by rollup (a) having count(*) > 3
%%
select a, big_id, count(*) from mid group by a, rollup (big_id)
%%
select a, big_id, count(distinct id) from mid group by rollup (a, big_id)
%%
select a, big_id, array_agg(id order by id) from mid group by cube (a, big_id)
%%
select a + 1, count(*) from mid group by rollup (a + 1)
%%
select a, count(*) from mid group by rollup (a) order by a desc
%%
select a, big_id, count(*) from mid group by rollup (a, big_id) order by big_id limit 5
%%
select a, count(*), generate_series(1, 2) from mid group by rollup (a)
%%
select a, sum(count(*)) over (order by a) from mid group by rollup (a)
%%
select distinct a, count(*) from mid group by rollup (a)
%%
set enable_hashagg = off;
select a, big_id, count(*) from mid group by cube (a, big_id)
%%
set enable_hashagg = off;
select a, big_id, count(*) from mid group by grouping sets ((a), (big_id))
%%
set enable_sort = off;
select a, big_id, count(*) from mid group by cube (a, big_id)
%%
set work_mem = 64;
select id, a, count(*) from big group by grouping sets ((id), (a), (id, a))
%%
select * from (select a, big_id, count(*) n from mid group by cube (a, big_id)) q where a = 3
%%
select * from (select a, count(*) n from mid group by rollup (a)) q join tiny on q.a = tiny.x
%%
select s.v, m.a, count(*) from small s join mid m on m.id = s.id group by grouping sets ((s.v), (m.a))
%%
select a, big_id, count(*) from mid group by grouping sets (cube (a, big_id), a)
%%
select x, y, count(*) from tiny group by distinct rollup (x), rollup (x, y)
%%
select v as k, count(*) from small where v = 3 group by rollup (v)
%%
select count(*) from small where false group by grouping sets ((), v)
%%
select x from tiny group by rollup (x)
%%
select 1 as one from tiny group by grouping sets ((), ())
%%
select 1 as one from tiny group by grouping sets ((), (), ()) having random() < 2
%%
select grouping(t1.c1), count(*) from (select t2.x as c0, t2.y as c1 from tiny t2 where t2.x in (1, 1, 5) union all select t3.a, t3.id from big t3 where t3.id = 3869) t1 group by grouping sets ((t1.c1, t1.c1), (t1.c1, t1.c0), (t1.c1), ()) having count(*) > 2
%%
select k, d, count(*) from (select id, xmin as k, d from keyed) s where d = 1 group by k, d
%%
select distinct xmin, d from keyed where d = 1
%%
select xmin, d, a from keyed where d = a group by d, xmin, a
