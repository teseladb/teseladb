select id, nextval('numbers') from big order by id limit 10
%%
select id, random() from big order by id limit 10
%%
select id, unnest(array[1, 2]) from big order by id limit 10
%%
select id, sum(a) over (order by id) from big order by id limit 10
%%
select id, rank() over (partition by a order by id) from big limit 10
%%
select count(*) from big t1 join big t2 on t1.id = case when t2.a < all (select 10000) then t2.a end
%%
select * from threes where a = 1 and (b = 1 or b = 2) and c = 2
%%
select * from threes where a = 1 and (b = 1 or b = 2 or c = 3)
%%
set enable_seqscan = off;
select count(*) from big
%%
set enable_seqscan = off; set max_parallel_workers_per_gather = 2; set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0;
select * from threes order by a, b, c
%%
set enable_seqscan = off; set max_parallel_workers_per_gather = 2; set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set enable_bitmapscan = off;
select a, count(d) from threes group by a
%%
set enable_seqscan = off; set max_parallel_workers_per_gather = 2; set parallel_setup_cost = 0; set parallel_tuple_cost = 0; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0;
select * from (select * from threes order by a) t order by a, d
%%
select * from boxes where f1 << box '((10,10),(20,20))'
%%
select * from boxes where f1 <@ box '((10,10),(20,20))'
%%
select * from boxes where f1 && box '((15,10),(15,20))'
%%
select * from boxes order by f1 <-> point '(3,3)' limit 5
%%
select * from split_or where a = 1 and (b = 1 or b = 2) and c = 2
%%
select t1.id, avg(t1.a), count(distinct t1.b) from big t1 group by t1.id
%%
select a, count(distinct id) from mid group by a
%%
select t2.id, sum(t2.id) from wide t1 left join small t2 on t1.q = t2.v join keyed t3 on t2.v = t3.a group by t2.id
%%
select t1.b, min(t2.a), min(t3.a) from big_view t1 left join made t2 on t1.a = t2.a and t2.a <> 86 join threes t3 on t2.a = t3.c group by t1.b
%%
(select t1.p, t4.id from wide t1, big t4 where t1.p = t4.id and t4.a = 5) intersect (select t5.at, t5.at from measure t5)
