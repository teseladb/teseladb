select id from small union select x from tiny
%%
select id, v from small union select x, y from tiny order by 1
%%
select id, v from small union select x, y from tiny order by 2 desc limit 5
%%
select id from small union select x from tiny union select a from mid
%%
select id from small union all select x from tiny union select a from mid
%%
select id from small union (select x from tiny union all select a from mid)
%%
select id from small union all (select x from tiny union select a from mid)
%%
select id from small intersect select x from tiny
%%
select id from small intersect all select x from tiny
%%
select id from small except select x from tiny
%%
select id from small except all select x from tiny
%%
select id, w from small except select id, t from mid order by 2, 1
%%
select id from big intersect select big_id from mid
%%
select id from big except select id from small
%%
select a from big union select a from mid
%%
select a, b from big intersect select a, id from mid limit 3
%%
set enable_hashagg = off;
select a, b from big intersect select a, id from mid
%%
set enable_sort = off;
select a, b from big union select a, id from mid
%%
select id from small union select x from tiny where false
%%
select id from small where false union select x from tiny where false
%%
select id from small where false union all select x from tiny where false union select 3
%%
select id from small intersect select x from tiny where false
%%
select id from small except select x from tiny where false
%%
select id from small except all select x from tiny where false
%%
select id from small where false except select x from tiny
%%
select id from small union select n from big
%%
select v from small union select f from big order by 1
%%
select w from small union select 'x' union select null
%%
select 1 as a union select 2 union all select 3
%%
select 1 union select '7'::text::int
%%
select id, v from small intersect select x, y from tiny except select id, a from mid
%%
select id from small intersect (select x from tiny union select a from mid)
%%
select id from (select id, v from small union select x, y from tiny) u where id < 5
%%
select u.id, m.a from (select id from small union select x from tiny) u join mid m on m.id = u.id
%%
select id from small where id in (select x from tiny union select a from mid)
%%
select id from small s where exists (select 1 from tiny where x = s.id union select 2 from mid where a = s.v)
%%
select count(*) from (select id from small except select x from tiny) u
%%
select distinct v from small union select y from tiny
%%
select v, count(*) from small group by v union select y, 1 from tiny
%%
(select id from small order by id limit 3) union (select x from tiny order by x limit 2)
%%
select id from small union select x from tiny order by id offset 2
%%
select k, p from wide union select id, p from piece
%%
select from small union select from tiny
%%
select from small intersect select from tiny
%%
select from small union all select from tiny
%%
select w collate "C" from small union select t from mid
%%
select row(id, v) from small union select row(x, y) from tiny
%%
select array[id] from small intersect select array[x] from tiny
%%
insert into small (id, v, w) select id, a, 'x' from mid union select x, y, 'y' from tiny
%%
with u as (select id from small union select x from tiny) select * from u a, u b where a.id = b.id
%%
-- params (int) (5)
select id from small where id < $1 union select x from tiny where x < $1
%%
with recursive r(n) as (select 1 union all select n + 1 from r where n < 10) select * from r
%%
with recursive r(n) as (select 1 union select n + 1 from r where n < 10) select sum(n) from r
%%
with recursive r(id, d) as (select id, 0 from small where id = 1 union all select m.id, d + 1 from r join mid m on m.a = r.id) select * from r where d < 3
%%
with recursive r(id) as (select x from tiny union select m.id from r join mid m on m.a = r.id) select id from r order by id limit 4
%%
with recursive r(id) as (select x from tiny union (select a from mid, r where mid.id = r.id union all select id from small where v = 3)) select count(*) from r
%%
with recursive r(a, b) as (select 1, 'x'::text union all select a + 1, b || 'y' from r where a < 5) select r.b, s.id from r join small s on s.id = r.a
%%
with recursive r(n) as (values (1) union all select n + 1 from r where n < 3), q(m) as (select n from r union select m * 2 from q where m < 100) select * from q
%%
select s.id, (with recursive r(n) as (select s.id union all select n - 1 from r where n > 0) select count(*) from r) from small s where s.id < 4
%%
set recursive_worktable_factor = 3;
with recursive r(n) as (select id from small union select n + 1 from r where n < 10) select * from r
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a from big union select a from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, b from big union all select a, id from mid order by 1
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_bitmapscan = off;
select id from big where a = 3 union select big_id from mid union all select x from tiny
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select a, b from big intersect select a, id from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_bitmapscan = off;
select id from big union select n from big where b < 9
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_hashagg = off;
select a from big union select a from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_parallel_append = off;
select a from big union select a from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from (select a from big union select a from mid) u
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
(select a from big limit 5) union select a from mid
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
set enable_bitmapscan = off;
with recursive r(n) as (select id from big where a = 1 union select n + 1 from r where n < 10) select * from r
%%
select t.x, u.v from tiny t join (select a, id as v from big union all select 7, 8) u on u.a = t.x where t.y = 3
%%
select t.x, u.v from tiny t left join (select b, id as v from big union all select 7, 8 union all select 9, null) u
  on u.b = t.x where t.y = 3
