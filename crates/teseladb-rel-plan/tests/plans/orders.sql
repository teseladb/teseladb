select id, a from big order by a, id limit 10
%%
select id, a from big order by a, n limit 10
%%
select id, a from big order by a, b, n
%%
set enable_incremental_sort = off;
select id, a from big order by a, id limit 10
%%
select a, b, count(*) from big group by a, b order by a limit 5
%%
select b, a, count(*) from big group by b, a order by a limit 5
%%
select n, a, count(*) from big group by n, a order by a, n limit 5
%%
set enable_hashagg = off; set enable_seqscan = off;
select b, a, count(*) from big group by b, a
%%
set enable_hashagg = off; set enable_seqscan = off; set enable_group_by_reordering = off;
select b, a, count(*) from big group by b, a
%%
set enable_hashagg = off; set enable_seqscan = off; set enable_incremental_sort = off;
select n, a, count(*) from big group by n, a
%%
set enable_hashagg = off; set enable_seqscan = off;
select distinct b, a from big
%%
set enable_hashagg = off; set enable_seqscan = off; set enable_distinct_reordering = off;
select distinct b, a from big
%%
select distinct on (a) a, b from big order by a, b limit 7
%%
select distinct on (a, n) a, b from big order by n, a, b limit 7
%%
select distinct a from big where a = 4
%%
select array_agg(id order by v) from small
%%
select v, array_agg(id order by w) from small group by v
%%
select v, array_agg(id order by w), array_agg(id order by w, id), count(distinct id) from small group by v
%%
select v, array_agg(id order by w), array_agg(id order by id), count(distinct id) from small group by v having max(w order by id) > 'w'
%%
select count(distinct v), sum(v) from small
%%
select array_agg(id order by v) filter (where id > 3), array_agg(id + 1 order by w) filter (where id > 3) from small
%%
select array_agg(id order by random()) from small
%%
select percentile_cont(0.5) within group (order by v) from small
%%
set enable_presorted_aggregate = off;
select v, array_agg(id order by w) from small group by v
%%
select a, array_agg(b order by n) from big group by a limit 3
%%
select v, array_agg(id order by v) from small group by v
%%
select x.a, y.t from big x join mid y on x.a = y.a order by x.a, y.id limit 20
%%
select sum(a) from nested_2 group by b having avg(a * (random() <= 1)::int) > 100 order by 1
%%
select sum(a) from nested_2 group by b
%%
select c, count(a) from nested_2 group by c
