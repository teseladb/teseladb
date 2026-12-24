select min(id) from big
%%
select max(id) from big
%%
select min(id), max(id) from big
%%
select max(id) from big where a = 7
%%
select max(n) from big where a = 7
%%
select min(n) from big where a = 7 and n > 500
%%
select max(b) from big where b < 100
%%
select max(a) + 1, 'x' from big
%%
select max(id) from big having max(id) > 5
%%
select max(id) from big having count(*) > 5
%%
select max(id), count(*) from big
%%
select max(f) from big
%%
select max(id) from big where id < 0
%%
select min(id) from big order by 1
%%
select distinct max(id) from big
%%
select max(id), generate_series(1, 3) from big
%%
select max(id) from big limit 3
%%
select max(id) filter (where b > 3) from big
%%
select max(id) from big, tiny
%%
select max(id) from big where b in (select x from tiny)
%%
select max(id) from big where b = (select max(x) from tiny)
%%
select s.id, (select max(b.n) from big b where b.a = s.id) from small s
%%
select s.id, (select max(b.id) from big b where b.id < s.id) from small s
%%
select max(at) from measure
%%
select min(at), max(who) from measure
%%
select max(at) from measure where who = 3
%%
select max(id) from elder
%%
select max(lower(b)) from keyed
%%
select max(q) from wide where p = 3
%%
select max(p) from wide
%%
select min(w) from kinds
%%
select max(d) from kinds
%%
select max(x) from (select id x from big union all select id from mid) u
%%
select max(x) from (select id x from big union all select x from tiny) u
%%
select max(id) from big group by ()
%%
select max(id) from big group by a
%%
with t as (select max(id) m from big) select * from t
%%
select * from small where id = (select max(id) from big)
%%
select max(id) from (select id from big where a = 7) q
%%
select max(distinct id) from big
%%
select max(id) over () from big
%%
select min(id) from only big b where b.c is not null and b.id is not null
%%
insert into tiny select max(id), min(id) from big
%%
update small set v = (select max(id) from big) where id = 3
%%
select every(b > 0) from big
%%
select max(x) from (values (1), (2)) v(x)
%%
set enable_indexscan = off;
select max(id) from big
%%
set enable_indexonlyscan = off;
select max(id) from big where b is not null
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select max(id) from big
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select max(id) from big where b > 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select max(x) from (select id x from big union all select id from mid) u
%%
set enable_seqscan = off;
select min(lower(b)) from keyed
%%
set enable_seqscan = off;
select s.v, (select max(lower(b)) from keyed) from small s, tiny t, mid m where s.id = m.id and t.x = m.id
%%
set enable_seqscan = off; set enable_indexscan = off;
select count(*) from (select a from keyed where lower(b) = 'c' offset 0) q
%%
set enable_seqscan = off;
select v, (select max(lower(b)) from keyed where lower(b) > 'c') from small
%%
select a from keyed where lower(b) > 'b95'
%%
select a from keyed where lower(b) < 'b2'
%%
select a from keyed where lower(b) >= 'b1' and lower(b) < 'b11'
