select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set enable_hashagg = off;
select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
select t1.a, avg(t2.c + t3.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b join eager_agg_t3 t3 on t2.a = t3.a group by t1.a order by t1.a
%%
set enable_hashagg = off;
select t1.a, avg(t2.c + t3.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b join eager_agg_t3 t3 on t2.a = t3.a group by t1.a order by t1.a
%%
select t1.a, avg(t2.c) from eager_agg_t1 t1 right join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
select t2.b, avg(t2.c) from eager_agg_t1 t1 left join eager_agg_t2 t2 on t1.b = t2.b group by t2.b order by t2.b
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set geqo_threshold = 2;
select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set geqo_threshold = 2;
select t1.a, avg(t2.c + t3.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b join eager_agg_t3 t3 on t2.a = t3.a group by t1.a
%%
select t1.a, avg(t2.c + random()) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
select t1.a, avg(t2.c) filter (where random() > 0.5) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set enable_eager_aggregate = off;
select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set min_eager_agg_group_size = 200;
select t1.a, avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a order by t1.a
%%
set min_eager_agg_group_size = 0;
select t1.a, count(*), sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.a group by t1.a
%%
select t2.b, sum(t2.c), max(t1.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t2.b
%%
select t1.b, count(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.b
%%
select t1.a, sum(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a having max(t2.a) > 5 order by sum(t2.c)
%%
select t1.a, array_agg(t2.c order by t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a
%%
select t1.a, sum(t2.c) over (), sum(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a, t2.c
%%
select t1.a + 1, sum(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a + 1
%%
select t1.a, t1.c, sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t1.a, t1.c
%%
select t2.c, sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b group by t2.c
%%
select t1.a, sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b and t1.c < t2.c group by t1.a
%%
select t1.a, sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b where t2.c > 100 group by t1.a limit 3
%%
select t1.a, sum(t2.a) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b where exists (select 1 from eager_agg_t3 t3 where t3.a = t2.a) group by t1.a
%%
select t1.a, t1.b, count(*) filter (where t2.a > 5) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b, tiny group by t1.a, t1.b
%%
select k.id, k.b, sum(b.n) from keyed k join big b on b.a = k.id group by k.id
%%
set min_eager_agg_group_size = 0;
select k.id, k.b, sum(k.c), count(*) from keyed k join big b on b.a = k.a group by k.id
%%
select m.t, sum(b.n), count(*) from mid m join big b on b.a = m.a group by m.t
%%
select s.id, max(b.id) from small s join big b on b.b = s.id join mid m on m.id = b.a group by s.id order by 2 limit 5
%%
select avg(t2.c) from eager_agg_t1 t1 join eager_agg_t2 t2 on t1.b = t2.b
%%
select t1.a, sum(t2.a) from eager_agg_t1 t1, lateral (select t2.a from eager_agg_t2 t2 where t2.b = t1.b) t2 group by t1.a
%%
select t1.a, sum(t2.c) from eager_agg_t1 t1 left join (select a, b, coalesce(c, 1) as c from eager_agg_t2) t2 on t1.b = t2.b group by t1.a
