select id, c from big where f < 300
%%
select id from big where f < 300 and lower(c) = 'x'
%%
select id from big where lower(c) = 'x'
%%
select a, sum(b) from big group by a
%%
select a, count(*), avg(n) from big where b > 10 group by a having count(*) > 3 order by a
%%
select count(*) from wide
%%
select a, string_agg(c, ',') from big group by a
%%
select * from keyed where id = 7
%%
set enable_mergejoin = off; set enable_hashjoin = off;
select tiny.y, keyed.b from tiny join keyed on keyed.id = tiny.x
%%
set enable_mergejoin = off; set enable_hashjoin = off;
select tiny.y, keyed.b from tiny left join keyed on keyed.id = tiny.x
%%
set enable_hashjoin = off; set enable_mergejoin = off; set enable_memoize = off;
select mid.t, keyed.b from mid join keyed on keyed.id = mid.big_id where keyed.a < 50
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select big.id, mid.t from big join mid on big.a = mid.a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, a from big where f < 300 order by a, id
