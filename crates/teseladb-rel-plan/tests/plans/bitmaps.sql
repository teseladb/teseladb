select id from keyed where c > 36 and d = 30
%%
select id from keyed where c > 30 and d = 30
%%
select id from keyed where c is null and a = 5
%%
select id from keyed where c is null and a = 5 for update
%%
select id from keyed where c is null and a < 3
%%
select a from keyed where c is null order by a
%%
select k.id from keyed k join small s on k.d = s.id where k.a = 7 and s.v = 3
%%
select k.id from keyed k join tiny t on k.a = t.x where k.c is null and t.y = 10
%%
update keyed set b = 'q' where c is null and a = 5
%%
select id from kinds where w like 'word12%'
%%
select id from kinds where w like 'word123'
%%
select id from kinds where w like 'word%5%x'
%%
select id from kinds where w like '%99%'
%%
select id from kinds where w ilike 'WORD1%'
%%
select id from kinds where w ilike '12%'
%%
select id from kinds where w ~ '^word12'
%%
select id from kinds where w ~ '^word123$'
%%
select id from kinds where w ~ '[0-9]+x$'
%%
select id from kinds where w ~ 'a|(b[^c]d){2}.\d*'
%%
select id from kinds where w ~* '^word1'
%%
select id from kinds where w ^@ 'word12'
%%
select id from kinds where starts_with(w, 'word12')
%%
select id from kinds where textlike(w, 'word12%')
%%
select id from kinds where d like 'Name 1%'
%%
select id from kinds where d like 'Name 12'
%%
select id from kinds where d like '%1'
%%
select id from kinds where d ~ '^Name 1'
%%
select id from kinds where raw like '\x0001'::bytea || '%'::bytea
%%
select id from kinds where raw like '\x000105'::bytea
%%
select id from kinds where w like h
%%
select k.id from kinds k, tiny t where k.w like 'word' || t.x::text || '%'
%%
select k.id from kinds k, mid m where k.w like m.t
%%
select s.w, b.c from small s join big b on b.id = s.id where s.v = 4
%%
select s.w, count(b.id) from small s left join mid m on m.a = s.id left join big b on b.id = m.big_id where s.v < 3 group by s.w order by s.w
%%
select w.k, s.w, t.x from wide w, small s, tiny t where w.p = s.v and w.q = t.x and s.id = t.y
%%
select b.id from big b join big c on b.id = c.id join big d on c.id = d.id where d.a = 5
%%
select b.id, m.id from big b join mid m on b.b = m.big_id and b.a = 5
%%
select t.x, b.id from tiny t left join big b on b.a = t.x and b.n > t.y
%%
select x.id from big x, big y where x.id = y.id and x.id = 5
%%
select c.t, w.k from piece c join wide w on c.p = w.p and c.q = w.q where c.p = 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where b = (select max(v) from small)
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id, row_number() over (order by id) from big where a = 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.id from (select id, a from big where b > 3) x where x.a = 5
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select x.id from (select id, a from big limit 1000) x where x.a = 5
%%
set enable_indexscan = off;
select * from measure where at = 10 or at = 1500
%%
select * from measure where at < 100 or at >= 2900
%%
select * from measure order by who
%%
select * from measure order by who, at limit 20
%%
select * from only elder where id < 10
%%
select * from elder where id = 700
%%
set enable_hashjoin = off;
set enable_mergejoin = off;
select m.at, s.v from small s join measure m on m.at = s.id where s.v = 3
%%
select * from measure where who = (select x from tiny limit 1) and at < 2000
%%
update measure set at = at + 1 where who = 3 returning at, note
%%
delete from elder where id < 5
%%
update elder set name = 'x' where id > 990 returning id, tableoid
%%
select * from elder where id < 10 for share
%%
select id, c from big where a = 7 and n < 3000 order by n
%%
select a, count(*), sum(n) from big where id < 500 group by a having count(*) > 2 order by 2
%%
select id from big where id in (1, 5, 9) and b is not null
%%
update big set a = a + 1 where id = 5 returning id, a
%%
select k from wide where p = 3 and q > 100 for update
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big where a = 3 union select big_id from mid union all select x from tiny
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select id from big union select n from big where b < 9
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
with recursive r(n) as (select id from big where a = 1 union select n + 1 from r where n < 10) select * from r
%%
select * from (select id, a from big where b = 3) s where s.a > 10
%%
with t as materialized (select id, a from big where a = 5) select * from t where id < 100
%%
select t.x, l.c from tiny t left join lateral (select b.c, t.y from big b where b.id = t.x offset 0) l on true
%%
select id from small s where v = 1 and exists (select 1 from mid m join big b on b.id = m.big_id where m.a = s.v and b.a = 3)
%%
select * from (select id, a, rank() over (partition by a order by id) r from big) s where r <= 2 and a = 7
%%
select * from big where a = 7 and b = 3
%%
select * from big where a = 7 or b = 3
%%
select * from big where a = 7 or b = 3 or id = 9
%%
select * from big where (a = 7 and n < 500) or b = 3
%%
select * from big where (a = 7 and (b = 2 or b = 3)) or id < 10
%%
select * from big where a = 7 or b = 3 or c = 'x'
%%
select * from big where (a = 7 or b = 3) and n < 4000
%%
select * from big where (a = 7 or b = 3) and (id < 500 or n < 700)
%%
select * from big where a in (1, 2, 3) and b in (4, 5)
%%
select * from big where a < 5 and b < 20
%%
select * from big where b < 50 and f > 0.5
%%
select * from big where a = 7 and b = 3 and id < 5000
%%
select count(*) from big where a = 7 or b = 3
%%
select count(*) from big where b between 3 and 9
%%
select * from big where a = 7 or b is null
%%
select * from big where not (a <> 7 and b <> 3)
%%
select * from big where a = 7 or b = 3 order by id limit 5
%%
select * from keyed where a = 7 and d < 30
%%
select * from keyed where (c is null and a = 5) or d = 3
%%
select * from keyed where a = 7 and (d = 3 or d = 9)
%%
select * from keyed where (a = 7 and d = 3) or (a = 7 and d = 9)
%%
select * from keyed where c > 36 and d < 60 or a = 3
%%
select * from kinds where w like 'word12%' or w = 'x'
%%
select * from kinds where w like 'word12%' or d like 'Name 1%'
%%
select * from kinds where w like 'word12%' and d like 'Name 1%'
%%
select * from tiny t join big b on b.a = t.x
%%
select * from tiny t join big b on b.a = t.x or b.b = t.y
%%
select * from tiny t join big b on b.a = t.x and b.b = t.y
%%
select * from tiny t join big b on b.a = t.x and b.b < 100
%%
select * from tiny t join big b on (b.a = t.x or b.b = t.y) and b.id < 3000
%%
select * from tiny t, small s, big b where b.a = t.x and b.b = s.id and s.v = 3
%%
select * from small s where exists (select 1 from big b where b.a = s.v and b.b = 3)
%%
select * from small s where exists (select 1 from big b where b.a = s.v or b.b = s.id)
%%
select s.id, (select count(*) from big b where b.a = s.id) from small s
%%
select s.id, (select count(*) from big b where b.a = s.id or b.b = s.v) from small s
%%
select * from tiny t left join lateral (select * from big b where b.a = t.x or b.b = 4) q on true
%%
select * from tiny t, lateral (select * from big b where b.a = t.x offset 0) q
%%
delete from big where a = 7 and b < 300
%%
update big set f = 0 where a = 7 or b = 3
%%
select * from big where a = 7 or b = 3 for update
%%
select * from measure where at < 1500 and who = 3
%%
select * from measure where who = 3
%%
select * from measure m join tiny t on m.who = t.x
%%
select * from elder where id < 100
%%
select * from big where a = 7 and now() > '2020-01-01' and b < 500
%%
set work_mem = 64;
select * from big where b < 5000 and f > 0.1
%%
set enable_seqscan = off; set enable_indexscan = off;
select id from big where a = 7 and a < 10
%%
set enable_seqscan = off; set enable_indexscan = off;
select * from big where a = 3 and a = 3 and b > 2
%%
set enable_seqscan = off; set enable_indexscan = off;
select * from big where id = 3 or id = 5 or id = 7
%%
set enable_seqscan = off; set enable_indexscan = off;
select * from kinds where w like 'word12%' or w like 'word13%'
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from big where a = 7 or b = 3
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from big where a < 30 and b < 200
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from big where b < 900
%%
select * from wide where (p, q) > (3, 100) order by p, q limit 5
%%
select * from wide where (p, q) <= (1, 50)
%%
select k from wide where (3, 100) > (p, q)
%%
select k from wide where (p, k) > (48, 7)
%%
select k from wide where (p, k) >= (48, 7) and q = 5
%%
select k from wide where (p, q, k) < (2, 7, 9)
%%
select k from wide where (7, p) < (k, 2)
%%
select w.k from tiny t join wide w on (w.p, w.q) > (t.x + 40, t.y)
%%
set enable_seqscan = off; set enable_bitmapscan = off;
select id from big where id = 3 or id = 5 or 7 = id
%%
set enable_seqscan = off; set enable_bitmapscan = off;
select b.id from tiny t join big b on b.id = t.x or b.id = t.y
%%
select * from measure where at = 10 or at = 1500
%%
select count(*) from big where a = 7 and (b = 3 or b = 5)
%%
select count(*) from big where a = 7 and (b < 42 or b < 99 or 43 > b or 42 > b)
%%
select count(*) from big where a = 7 and (b = 3 or b = 9 or id < 20) or b = 41
%%
select count(*) from big where a = 7 and (b = 3 or b = 4 or b = 9 and id < 50)
%%
select count(*) from big where a = 7 and (b = 3 or b = 4 or id < 20)
