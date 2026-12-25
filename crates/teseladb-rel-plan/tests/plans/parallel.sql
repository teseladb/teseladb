set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from wide where p > 5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, count(*), sum(b), avg(f) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, sum(b) from big group by a having sum(b) > 100 order by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_hashagg = off;
select a, sum(b) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select avg(n) from big where b > 10
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, count(distinct b) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, array_agg(id) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, a from big order by a, id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, a from big order by a, id limit 10
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, a + 1 from big where b is not null limit 5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select distinct a from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select distinct a, b from big order by a, b
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select distinct on (a) a, b from big order by a, b
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select big.id, small.w from big join small on big.a = small.v where big.b > 50
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_parallel_hash = off;
select big.id, mid.t from big join mid on big.id = mid.big_id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select big.id, mid.t from big join mid on big.id = mid.big_id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select w.k, big.id from wide w join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select w.k, big.id from wide w left join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select w.k, big.id from wide w right join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select w.k, big.id from wide w full join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_hashjoin = off;
select w.k, big.id from wide w join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_hashjoin = off;
set enable_mergejoin = off;
select w.k, big.id from wide w join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_hashjoin = off;
set enable_nestloop = off;
select w.k, big.id from wide w left join big on w.k = big.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where exists (select 1 from mid where mid.big_id = big.id)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where not exists (select 1 from mid where mid.big_id = big.id)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where id in (select p from wide)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from big join mid on big.a = mid.a join small on small.id = mid.a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where id < 3000
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_seqscan = off;
select id from big where id < 5000
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_seqscan = off;
select a, n from big where a > 10
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_seqscan = off;
select a, n from big where a > 10 order by a, n
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_seqscan = off;
select a, count(*) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from big where ctid > '(10,1)' and ctid < '(70,5)'
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where b = (select max(v) from small)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, (select w from small where small.id = big.a) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, random() from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where random() < 0.5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, random() from big order by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, sum(b) over (partition by a) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, row_number() over (order by id) from big where a = 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.a, x.c from (select a, count(*) c from big group by a) x join small on small.id = x.a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.id from (select id, a from big where b > 3) x where x.a = 5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.id from (select id, a from big limit 1000) x where x.a = 5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.id, y.k from (select id, a from big offset 0) x join (select k, p from wide offset 0) y on x.id = y.k
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
with c as materialized (select a, count(*) n from big group by a) select * from c where n > 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big for update
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select generate_series(1, 2), id from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, a from big order by generate_series(1, 2), id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select big.id, s from big, generate_series(1, 1000) s where big.id = s
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set parallel_leader_participation = off;
select a, count(*) from big group by a
%%
set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 1;
select a, count(*) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_gathermerge = off;
select id, a from big order by a, id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set debug_parallel_query = on;
select 1
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set debug_parallel_query = on;
select id from small where id = 4
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set debug_parallel_query = regress;
select id from small where id = (select max(id) from tiny, small where x = v)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0;
set parallel_setup_cost = 1000;
set parallel_tuple_cost = 0.1;
select * from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0;
set parallel_setup_cost = 1000;
set parallel_tuple_cost = 0.1;
select a, sum(f) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 1024;
select a, count(*) from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, b, count(*) from big group by a, b order by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select min(f), max(n), stddev(b), string_agg(c, ',') from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select sum(n) filter (where b > 3) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from big having count(*) > 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a from big group by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select percentile_cont(0.5) within group (order by b) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, count(*) from big group by rollup (a)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select b1.id from big b1 join big b2 on b1.id = b2.b join wide on wide.k = b2.id order by b1.id

%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from measure
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select who, count(*) from measure group by who
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from measure order by at
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select at from measure where at < 1500 and val > 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_parallel_append = off;
select * from measure
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from place
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from measure where at < 900
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big union all select id from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x, count(*) from (select a x from big union all select a from mid) u group by x
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select m.val, s.w from measure m join small s on m.who = s.id
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select at from measure where at < 900 order by who
%%
set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select sum(a) from by_three
%%
set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set max_parallel_workers_per_gather = 4;
select sum(a) from by_three
%%
set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set max_parallel_workers_per_gather = 4;
select a from by_three where a between 100 and 3000
%%
set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set max_parallel_workers_per_gather = 4; set enable_seqscan = off;
select b from by_three where a > 10
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select sum(a) from by_none
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from by_none n join by_three t on n.a = t.a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select sum(a) from (select a from by_three union all select a from by_none) u
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from half_full
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select array_dims(array_agg(s)) from (select * from big) s
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select array_agg(a) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select array_agg(row(id, a)) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select array_agg(b) from big
