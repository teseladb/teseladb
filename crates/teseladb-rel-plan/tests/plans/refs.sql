update tiny set y = y + 1 returning y + 1
%%
update tiny set y = y + 1 where x = 1 returning y + 1, y, old.y + 1, new.y + 1
%%
update tiny set y = y + 1 from (values (1), (2)) v(n) where x = v.n returning y + 1, v.n, v.n + 1
%%
update tiny set y = y + s.v from small s where s.id = x returning y + s.v, s.v, upper(s.w)
%%
update tiny set y = upper(s.w)::int from small s where s.id = x returning upper(s.w)::int, y
%%
delete from tiny using small s where s.id = x returning y + s.v, s.w
%%
insert into tiny select v, v + 1 from small returning y, x + 1
%%
insert into small values (1, 2, 'a') on conflict (id) do update set v = small.v + excluded.v where small.v < excluded.v returning v + 1, w
%%
merge into tiny t using small s on t.x = s.id when matched and t.y + 1 > s.v then update set y = t.y + s.v when not matched then insert values (s.id, s.v + 1) returning merge_action(), t.y + s.v, old.y, s.v + 1
%%
select * from tiny where x < any (select id from mid where a > (select min(v) from small))
%%
select * from tiny where x > all (select a from mid where big_id > (select max(v) from small) limit 5)
%%
select * from tiny where (x, y) not in (select id, a from mid where a > (select min(v) from small))
%%
select generate_series(1, 2) from tiny group by 1
%%
select x, generate_series(1, x) g from tiny group by x, g having x > 1
%%
select * from (select id, a from big where a < 3) b for update
%%
select * from big_view where id < 9 for share
%%
select * from (select x from tiny union select id from small) u, mid m where m.id = u.x for update of m
%%
select * from tiny t left join lateral (select t.x as q from small s where s.id = t.y) l on true left join big b on b.id = l.q
%%
select * from tiny t left join lateral (select t.x + 1 as q, s.v from small s where s.id = t.y) l on true left join lateral (select b.id, l.q as z from big b where b.id = l.q) k on true
%%
select id, v from small union all select x, y from tiny order by 2, 1 limit 4
%%
select x::int8 from tiny intersect select n from big order by 1
%%
select x::numeric from tiny except all select v from small
%%
(select x from tiny union all select v from small) intersect select a from mid
%%
select x from tiny union select null union select v::int8 from small
%%
select x, 'a' from tiny union select v, w from small order by 2
%%
select from tiny union select from small
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x::int8 from tiny union select n from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a from big union all select a from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select b.a from big b join (select v, sum(id) over (partition by v rows between 1 preceding and current row) t from small) s on b.a = s.v
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select b.a from big b join (select v, sum(id) over (partition by v rows between (random() * 0)::int preceding and current row) t from small) s on b.a = s.v
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, generate_series(1, 2) from big order by a
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from (select a, generate_series(1, 2) + 1 from big) s join mid m on m.a = s.a
%%
select count(*) from tiny, small
%%
with recursive r(n) as (select 1 union all select n + 1 from r where n < 5) select * from r a, r b
