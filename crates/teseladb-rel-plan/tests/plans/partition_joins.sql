set enable_partitionwise_join = on;
select t1.a, t1.c, t2.b, t2.c from p1 t1, p2 t2 where t1.a = t2.b and t1.b = 0 order by t1.a, t2.b
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1 join p2 t2 on t1.a = t2.b
%%
set enable_partitionwise_join = on;
select count(*) from p1 t1 left join p2 t2 on t1.a = t2.b where t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1 right join p2 t2 on t1.a = t2.b where t2.a = 0 order by t1.a, t2.b
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from (select 50 phv, * from p1 where b = 0) t1 full join (select 75 phv, * from p2 where a = 0) t2 on t1.a = t2.b where t1.phv = t1.a or t2.phv = t2.b order by t1.a, t2.b
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1, p2 t2 where t1.a = t2.b and t1.a < 450 and t2.b > 250 and t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from (select * from p1 where a < 450) t1 left join (select * from p2 where b > 250) t2 on t1.a = t2.b where t1.b = 0 order by t1.a, t2.b
%%
set enable_partitionwise_join = on;
select t1.* from p1 t1 where t1.a in (select t2.b from p2 t2 where t2.a = 0) and t1.b = 0 order by t1.a
%%
set enable_partitionwise_join = on;
select t1.* from p1 t1 where not exists (select 1 from p2 t2 where t1.a = t2.b) and t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.* from p1 t1 where t1.a in (select t1.b from p2 t1, p3 t2 where t1.a = 0 and t1.b = (t2.a + t2.b) / 2) and t1.b = 0 order by t1.a
%%
set enable_partitionwise_join = on;
select t1.a, ss.t2a, ss.t2c from p1 t1 left join lateral (select t2.a as t2a, t3.a as t3a, t2.b t2b, t2.c t2c, least(t1.a, t2.a, t3.b) from p1 t2 join p2 t3 on (t2.a = t3.b)) ss on t1.c = ss.t2c where (t1.b + coalesce(ss.t2b, 0)) = 0 order by t1.a
%%
set enable_partitionwise_join = on;
select * from p1 t1 left join lateral (select t2.a as t2a, t3.a as t3a, least(t1.a, t2.a, t3.b) from p1 t2 join p2 t3 on (t2.a = t3.b)) ss on t1.a = ss.t2a where t1.b = 0 order by t1.a
%%
set enable_partitionwise_join = on;
select count(*) from p1 t1 left join lateral (select t1.b as t1b, t2.* from p2 t2) s on t1.a = s.b where s.t1b = s.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.b, (t3.a + t3.b) / 2 from p1 t1, p2 t2, p3 t3 where t1.a = t2.b and t1.a = (t3.a + t3.b) / 2 and t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.b, t3.a from (p1 t1 left join p2 t2 on t1.a = t2.b) left join p3 t3 on t1.a = (t3.a + t3.b) / 2 where t1.b = 0 order by t1.a, t2.b
%%
set enable_partitionwise_join = on;
select t1.a, t2.b, t3.a from (p1 t1 left join p2 t2 on t1.a = t2.b) right join p3 t3 on t1.a = (t3.a + t3.b) / 2 where t3.b = 0
%%
set enable_partitionwise_join = on;
select a, b from p1 full join p2 using (a, b)
%%
set enable_partitionwise_join = on;
select coalesce(t1.a, t2.b) from p1 t1 full join p2 t2 on t1.a = t2.b full join p1 t3 on coalesce(t1.a, t2.b) = t3.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1, p2 t2 where t1.a = t2.b and t1.a = 300
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1, p2 t2 where t1.a = t2.b order by t1.a limit 10
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1, p2 t2 where t1.a = t2.b and t1.a = 1 and t1.a = 2
%%
set enable_partitionwise_join = on;
select t1.a from p1 t1, p2 t2 where t1.b = t2.a
%%
set enable_partitionwise_join = on;
select t1.a from p1 t1 join p2 t2 on t1.a < t2.b
%%
set enable_partitionwise_join = on;
select t1, t2 from p1 t1 join p2 t2 on t1.a = t2.b
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from l1 t1 join l2 t2 on t1.c = t2.c and t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from l1 t1 left join l3 t2 on t1.c = t2.c
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from l3 t1 left join l1 t2 on t1.c = t2.c where t1.a < 50
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from l3 t1 full join l1 t2 on t1.c = t2.c and t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a from l3 t1 where exists (select 1 from l1 t2 where t1.c = t2.c)
%%
set enable_partitionwise_join = on;
select t1.a from l3 t1 where not exists (select 1 from l1 t2 where t1.c = t2.c)
%%
set enable_partitionwise_join = on;
select t1.c, count(*) from h1 t1 join h2 t2 on t1.a = t2.a and t1.b = t2.b group by t1.c
%%
set enable_partitionwise_join = on;
select t1.c from h1 t1 join h2 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from n1 t1 join n2 t2 on t1.a = t2.a and t1.b = t2.b and t1.c = t2.c
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from n1 t1 left join n2 t2 on t1.a = t2.a and t1.b = t2.b and t1.c = t2.c where t1.b = 0 order by t1.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from n1 t1 full join n2 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.* from n1 t1 where exists (select 1 from n2 t2 where t2.a = t1.a and t2.b = t1.b and t2.c = t1.c and t2.b = 3)
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p4 t1 join p5 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p1 t1 join p4 t2 on t1.a = t2.a where t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p1 t1 left join p4 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p4 t1 left join p1 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p1 t1 full join p4 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p1 t1 join p5 t2 on t1.a = t2.a
%%
set enable_partitionwise_join = on;
select t1.a, t2.a from p5 t1 left join p1 t2 on t1.a = t2.a where t1.b = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.a, t3.a from p1 t1 join p4 t2 on t1.a = t2.a join p5 t3 on t2.a = t3.a
%%
set enable_partitionwise_join = on;
select t1.a from p1 t1 where t1.a in (select a from p4 where b = 3)
%%
set enable_partitionwise_join = on;
select x.id, t.a, t.b from small x join (select t1.a, t2.b from p1 t1 join p2 t2 on t1.a = t2.b) t on t.a = x.id where x.id < 5
%%
set enable_partitionwise_join = on;
select t1.a, x.v from p1 t1 join p2 t2 on t1.a = t2.b, lateral (select t1.b + t2.a as v offset 0) x
%%
set enable_partitionwise_join = on;
update p1 set b = t2.a from p2 t2 where p1.a = t2.b
%%
set enable_partitionwise_join = on;
delete from p1 using p2 t2 where p1.a = t2.b and t2.a = 0
%%
set enable_partitionwise_join = on;
select t1.a, t2.b from p1 t1 join p2 t2 on t1.a = t2.b for update of t1
%%
set enable_partitionwise_join = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select t1.a, t2.b from p1 t1 join p2 t2 on t1.a = t2.b
%%
set enable_partitionwise_join = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select t1.a, t2.a from n1 t1 left join n2 t2 on t1.a = t2.a and t1.b = t2.b and t1.c = t2.c
%%
set enable_partitionwise_join = on;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select x, count(*) from g2 join p1 on g2.x = p1.a group by x
%%
set enable_partitionwise_join = on;
set enable_hashjoin = off;
set enable_mergejoin = off;
select t1.a, t2.b from p1 t1 join p2 t2 on t1.a = t2.b
%%
set enable_partitionwise_join = on;
set enable_hashjoin = off;
set enable_mergejoin = off;
select t1.a, t2.b from p1 t1 left join p2 t2 on t1.a = t2.b where t1.b = 0
%%
set enable_partitionwise_join = on;
set enable_hashjoin = off;
set enable_mergejoin = off;
select t1.a, s.b from p1 t1 join lateral (select t2.b, t1.b + t2.a as v from p2 t2) s on t1.a = s.b and s.v > 3
%%
set enable_partitionwise_join = on;
set enable_hashjoin = off;
set enable_mergejoin = off;
select t1.a, t2.b, t3.a from p1 t1 join p2 t2 on t1.a = t2.b join p1 t3 on t3.a = t2.b
%%
set enable_partitionwise_join = on;
set enable_hashjoin = off;
set enable_mergejoin = off;
select * from p1 t1 join lateral (select * from p2 t2 tablesample system (t1.b) repeatable (t1.a) where t2.b = t1.a) s on true
