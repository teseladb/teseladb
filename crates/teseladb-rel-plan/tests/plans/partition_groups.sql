set enable_partitionwise_aggregate = on;
select c, sum(a), avg(b), count(*), min(a), max(b) from g1 group by c having avg(d) < 15 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
select a, sum(b), avg(b), count(*), min(a), max(b) from g1 group by a having avg(d) < 15 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
select a, c, count(*) from g1 group by a, c
%%
set enable_partitionwise_aggregate = on;
select c, a, count(*) from g1 group by c, a order by c, a
%%
set enable_partitionwise_aggregate = on;
select c from g1 group by c order by 1
%%
set enable_partitionwise_aggregate = on;
select a from g1 where a < 3 group by a order by 1
%%
set enable_partitionwise_aggregate = on;
select c, sum(a) from g1 where 1 = 2 group by c
%%
set enable_partitionwise_aggregate = on;
select c, sum(a) from g1 where c = 'x' group by c
%%
set enable_partitionwise_aggregate = on;
select c, sum(a) from g1 where c in ('0000', '0005') group by c
%%
set enable_partitionwise_aggregate = on;
select c, sum(b order by a) from g1 group by c order by 1, 2
%%
set enable_partitionwise_aggregate = on;
select a, sum(b order by a) from g1 group by a order by 1, 2
%%
set enable_partitionwise_aggregate = on;
select a, count(distinct b) from g1 group by a
%%
set enable_partitionwise_aggregate = on;
select a, c, count(*) from g1 group by grouping sets ((a), (c))
%%
set enable_partitionwise_aggregate = on;
select c, sum(a) from g1 group by rollup(c)
%%
set enable_partitionwise_aggregate = on;
select sum(a), count(*) from g1
%%
set enable_partitionwise_aggregate = on;
select sum(a) from g1 having sum(a) > 3
%%
set enable_partitionwise_aggregate = on;
select x, sum(y), count(*) from g2 group by x
%%
set enable_partitionwise_aggregate = on;
select x + 1, count(*) from g2 group by x + 1
%%
set enable_partitionwise_aggregate = on;
select y, count(*) from g2 group by y having min(x) > 2
%%
set enable_partitionwise_aggregate = on;
select distinct c from g1
%%
set enable_partitionwise_aggregate = on;
select distinct x, y from g2
%%
set enable_partitionwise_aggregate = on;
select a, c, sum(b), avg(c::int), count(*) from g1 group by a, c having avg(b) < 15 limit 7
%%
set enable_partitionwise_aggregate = on;
select n.a, count(*) from n1 n group by n.a
%%
set enable_partitionwise_aggregate = on;
select n.c, count(*) from n1 n group by n.c
%%
set enable_partitionwise_aggregate = on;
select n.a, n.b, n.c, count(*) from n1 n group by n.a, n.b, n.c
%%
set enable_partitionwise_aggregate = on;
select a, b, count(*) from h1 group by a, b
%%
set enable_partitionwise_aggregate = on;
select a, count(*) from h1 group by a
%%
set enable_partitionwise_aggregate = on;
select a, count(*) from p5 group by a
%%
set enable_partitionwise_aggregate = on;
select count(*) from empty_parts group by a
%%
set enable_partitionwise_aggregate = on;
select c collate "C", count(*) from g1 group by c collate "C"
%%
set enable_partitionwise_aggregate = on;
select c, sum(random()) from g1 group by c
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select t1.a, sum(t1.b), count(*) from p1 t1, p2 t2 where t1.a = t2.b group by t1.a order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select t1.a, sum(t1.b), count(t2) from p1 t1, p2 t2 where t1.a = t2.b group by t1.a, t2.b order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select t1.b, sum(t1.a), count(*) from p1 t1, p2 t2 where t1.a = t2.b group by t1.b having sum(t1.a) > 5
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select b.b, sum(a.b) from p1 a left join p2 b on a.a = b.b group by b.b order by 1 nulls last
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select b.b, sum(a.b) from p1 a right join p2 b on a.a = b.b group by b.b
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select a.a, sum(b.a) from p1 a full join p2 b on a.a = b.b group by a.a
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select a.a, b.b, count(*) from (select * from p1 where a < 50) a left join (select * from p2 where b > 10) b on a.a = b.b where a.a > 5 or b.b < 20 group by a.a, b.b
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select t1.a, count(*) from p1 t1 join p4 t2 on t1.a = t2.a group by t1.a
%%
set enable_partitionwise_aggregate = on;
set enable_partitionwise_join = on;
select t1.x, sum(t2.y), count(*) from g2 t1, g2 t2 where t1.x = t2.x and t1.y = 3 group by t1.x
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select x, sum(y), avg(y), count(*) from g2 group by x having avg(y) < 33 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select y, sum(x), avg(x), count(*) from g2 group by y having avg(x) < 12 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select x from g2 group by x
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select sum(y) from g2
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select n.a, sum(n.b) from n1 n group by n.a
%%
set enable_partitionwise_aggregate = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select n.c, sum(n.b) from n1 n group by n.c
%%
set enable_partitionwise_aggregate = on;
set enable_hashagg = off;
select c, sum(a) from g1 group by c
%%
set enable_partitionwise_aggregate = on;
set enable_hashagg = off;
select a, sum(b) from g1 group by a
%%
set enable_partitionwise_aggregate = on;
set enable_hashagg = off;
select x, y, count(*) from g2 group by x, y order by y, x
%%
set enable_partitionwise_aggregate = on; set max_parallel_workers_per_gather = 2; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0;
select n.a, sum(n.b), count(*) from n1 n group by n.a having avg(n.b) < 3 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on; set max_parallel_workers_per_gather = 2; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0;
select n.a, sum(n.b), count(*) from n1 n group by n.a, n.b, n.c having avg(n.b) > 7 order by 1, 2, 3
%%
set enable_partitionwise_aggregate = on; set max_parallel_workers_per_gather = 2; set min_parallel_table_scan_size = 0; set parallel_setup_cost = 0;
select a, sum(b), avg(b), count(*) from g1 group by a having avg(b) < 7 order by 1, 2, 3
