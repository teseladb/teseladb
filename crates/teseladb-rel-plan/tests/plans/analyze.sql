explain (analyze, costs off, timing off, summary off, buffers off) select * from small where v > 2 order by v
%%
explain (analyze, costs off, summary off, format json) select * from small where v > 2 order by v
%%
explain (analyze, timing off, summary off, buffers off) select * from small s join tiny t on s.v = t.x and s.id <> t.y where s.id + t.y > 20
%%
set enable_mergejoin = off;
set enable_nestloop = off;
explain (analyze, timing off, summary off, buffers off, format json) select * from small s join tiny t on s.v = t.x
%%
set enable_mergejoin = off;
set enable_nestloop = off;
explain (analyze, costs off, timing off, summary off, buffers off) select * from small s join tiny t on s.v = t.x
%%
explain (analyze, timing off, summary off, buffers off) select b, count(*) from big group by b
%%
set work_mem = 64;
set hash_mem_multiplier = 1;
set enable_sort = off;
explain (analyze, timing off, summary off, buffers off) select b, c, count(*) from big group by b, c
%%
set work_mem = 64;
set hash_mem_multiplier = 1;
set enable_sort = off;
explain (analyze, timing off, summary off, buffers off, format json) select b, c, count(*) from big group by b, c
%%
set enable_mergejoin = off;
set enable_hashjoin = off;
explain (analyze, timing off, summary off, buffers off) select * from mid m join big b on b.id = m.a
%%
set enable_mergejoin = off;
set enable_hashjoin = off;
explain (analyze, costs off, timing off, summary off, buffers off, format yaml) select * from mid m join big b on b.id = m.a
%%
explain (analyze, costs off, timing off, summary off, buffers off) select * from (select * from big order by a, n limit 1000) t order by a, n, c
%%
explain (analyze, costs off, timing off, summary off, buffers off, format json) select * from (select * from big order by a, n limit 1000) t order by a, n, c
%%
set enable_seqscan = off;
set enable_indexscan = off;
explain (analyze, costs off, timing off, summary off, buffers off) select * from big where a = 3 and b > 200
%%
set enable_seqscan = off;
set enable_indexscan = off;
explain (analyze, costs off, timing off, summary off, buffers off, format json) select * from big where a = 3
%%
explain (analyze, costs off, timing off, summary off, buffers off) select id from big where id in (1, 2000, 9000)
%%
explain (analyze, costs off, timing off, summary off, buffers off) with w as materialized (select * from small) select v, count(*) over (order by v) from w where id > 50
%%
explain (analyze, costs off, timing off, summary off, buffers off) select * from small s, tiny t where s.id < 0 and t.x > 1
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
set enable_hashagg = off;
explain (analyze, verbose, costs off, timing off, summary off, buffers off) select q, count(*) from wide group by q order by q
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
set enable_hashagg = off;
explain (analyze, verbose, costs off, timing off, summary off, buffers off, format json) select q, count(*) from wide group by q order by q
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
set parallel_leader_participation = off;
explain (analyze, costs off, timing off, summary off, buffers off) select q, count(*) from wide group by q
%%
set debug_parallel_query = regress;
explain (analyze, verbose, costs off, timing off, summary off, buffers off) select * from tiny
%%
explain (analyze, costs off, timing off, summary off, buffers off, serialize text) select * from small limit 3
