explain (verbose) select b.id, m.t from big b join mid m on b.id = m.big_id where m.a = 3 and b.c <> m.t
%%
explain (format json) select b.id, m.t from big b left join mid m on b.id = m.big_id where m.a = 3 or m.a is null
%%
explain (verbose, format xml) select s.id, t.y from small s left join tiny t on s.id = t.x where s.id < 7
%%
explain (verbose, format yaml, costs off) select s.id, t.y from small s full join tiny t on s.id = t.x
%%
explain (costs off, format json) select * from big where id = 7
%%
explain (costs off, format json) select id from big order by id desc limit 3
%%
explain (verbose, costs off) select id from big order by id desc limit 3
%%
set enable_seqscan = off;
explain (format json) select * from big where a = 3 and b = 4
%%
set enable_seqscan = off;
explain select * from big where a = 3 or b = 4
%%
set enable_seqscan = off;
set enable_indexscan = off;
explain (verbose, costs off) select * from big where id = 4
%%
explain (verbose, costs off) select * from small tablesample system (10 + 5) repeatable (3) where v > 2
%%
explain (costs off, format json) select * from small s tablesample bernoulli (50)
%%
explain (verbose, costs off) select g, h from generate_series(1, 10) g, rows from (generate_series(1, 3), unnest(array[1, 2])) h(h, i) where g < 4
%%
explain (costs off, format json) select g from generate_series(1, 10) g where g > 3
%%
explain (costs off, format json) select * from json_table('[1, 2]'::jsonb, '$[*]' columns (v int path '$')) x
%%
explain (verbose, costs off) select * from (values (1, 'a'), (2, 'b')) v(x, y) where x > 1
%%
explain (costs off) select * from small where ctid = '(0,1)' or ctid = '(0,2)'
%%
explain (costs off, format yaml) select * from small where ctid > '(0,1)' and ctid < '(0,9)'
%%
explain (verbose) with recursive r as (select 1 as n union all select n + 1 from r where n < 5) select * from r where n > 2
%%
explain (costs off, format json) with recursive r as (select 1 as n union select n + 1 from r where n < 5) select * from r
%%
explain (costs off) with w as materialized (select * from small where v = 1) select * from w a, w b where a.id = b.id
%%
explain (verbose, costs off) select id, (select max(y) from tiny t where t.x = s.id), v in (select x from tiny) from small s
%%
explain (costs off, format xml) select id, (select count(*) from tiny) from small s where exists (select from tiny t where t.x = s.id)
%%
explain (costs off) select id from small intersect select x from tiny
%%
explain (costs off, format json) select id from small except all select x from tiny
%%
explain (costs off) select id from small except select x from tiny
%%
explain (costs off) select id from small union select x from tiny
%%
explain (costs off, format json) select id from small union all select x from tiny
%%
explain (verbose, costs off) select v, count(*), sum(id) filter (where id > 3) from small group by v having count(*) > 2
%%
explain (costs off, format json) select v, count(*) from small group by v
%%
explain (costs off) select w, v, count(*) from small group by grouping sets ((w, v), (w), ())
%%
explain (costs off, format json) select w, v, count(*) from small group by grouping sets ((w, v), (w), (v), ())
%%
explain (costs off) select w, v, count(*) from small group by grouping sets ((w), (v), ())
%%
set enable_hashagg = off;
explain (costs off) select w, v, count(*) from small group by grouping sets ((w), (v), ())
%%
set enable_hashagg = off;
explain (costs off, format yaml) select w, v, count(*) from small group by grouping sets ((w), (v), ())
%%
set enable_hashagg = off;
explain (costs off) select v from small group by v having v > 3
%%
explain (costs off) select v, rank() over (partition by v order by id), sum(id) over (order by w rows between 2 preceding and current row) from small
%%
explain (verbose, costs off) select * from (select v, row_number() over w as n from small window w as (order by id)) t where n < 4
%%
explain (costs off, format json) select v, rank() over ("The Window") from small window "The Window" as (partition by v order by id desc)
%%
explain (costs off) select * from small order by v desc, w collate "POSIX" nulls first, id using >
%%
explain (costs off, format json) select * from small order by v desc nulls last, w
%%
set enable_seqscan = off;
explain (costs off) select * from big order by id, c desc limit 10
%%
explain (costs off, format json) select * from (select * from big order by a, n limit 1000) t order by a, n, c
%%
set enable_hashjoin = off;
set enable_mergejoin = off;
explain select * from mid m join big b on b.id = m.a
%%
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (verbose, format json) select m.id, b.c from mid m join big b on b.id = m.a
%%
set enable_hashjoin = off;
set enable_nestloop = off;
explain (verbose, costs off) select m.id, b.c from mid m join big b on b.id = m.a and m.t < b.c
%%
explain (costs off) select * from small s where not exists (select from tiny t where t.x = s.id)
%%
explain (costs off, format json) select * from small s where not exists (select from tiny t where t.x = s.id)
%%
explain (costs off) insert into tiny select id, v from small
%%
explain (costs off, format json) insert into tiny values (1, 2)
%%
explain (verbose, costs off) insert into keyed as k values (1, 2, 'b', 3, 4) on conflict (id) do update set c = excluded.c where k.d > 3 returning k.id, k.c
%%
explain (costs off) insert into keyed values (1, 2, 'b', 3, 4) on conflict do nothing
%%
explain (costs off, format json) insert into keyed values (1, 2, 'b', 3, 4) on conflict (a, b) do nothing
%%
explain (costs off) insert into keyed values (1, 2, 'b', 3, 4) on conflict (id) do select for update where keyed.c > 1 returning *
%%
explain (verbose, costs off) update small s set v = t.y from tiny t where t.x = s.id returning s.*
%%
explain (costs off, format xml) delete from small where id = 3
%%
explain (verbose, costs off) merge into small s using tiny t on t.x = s.id when matched and t.y > 10 then update set v = t.y when matched then delete when not matched then insert values (t.x, t.y, (select 'n'))
%%
explain (costs off) select 1 where false
%%
explain (costs off, format json) select * from small where false
%%
explain (verbose, costs off) select * from small s, tiny t where false
%%
explain (costs off) select max(id), min(id) from big
%%
explain (costs off) select 1 where current_user = 'a'
%%
explain (costs off) select * from small where current_user = 'a'
%%
explain (costs off) select * from small for update
%%
explain (costs off, format json) select distinct on (v) v, id from small order by v, id
%%
explain (costs off) select distinct v from small order by v
%%
explain (verbose, costs off) select id, generate_series(1, v) from small
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
explain (costs off) select count(*) from wide
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
explain (costs off, format json) select count(*) from wide
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
set enable_hashagg = off;
explain (verbose, costs off) select q, count(*) from wide group by q order by q
%%
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set max_parallel_workers_per_gather = 2;
explain (costs off) select * from wide w join big b on b.id = w.p where w.q > 3
%%
set enable_seqscan = off;
explain select * from tiny
%%
set enable_seqscan = off;
explain (costs off, format json) select * from tiny
%%
set debug_parallel_query = regress;
explain (costs off) select * from tiny
%%
explain (costs off) select * from big a, big b, big_view where a.id = b.id and b.id = big_view.id
%%
explain (verbose, costs off) select * from (select * from small limit 3) "T x" where v = 1
%%
explain (costs off, format json) select * from (select * from small limit 3) t where v = 1
%%
explain (verbose, costs off) select 'a' as "A b", current_date, now()
%%
explain (verbose, costs off) select grouping(ss.x) from tiny t cross join lateral (select (select t.x) as x) ss group by ss.x
%%
explain (verbose, costs off) select (select grouping(ss.x)) from tiny t cross join lateral (select (select t.x) as x) ss group by ss.x
