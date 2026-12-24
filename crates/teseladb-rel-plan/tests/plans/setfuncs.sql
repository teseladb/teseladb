select generate_series(1, 3)
%%
select id, generate_series(1, 3) from small
%%
select id, generate_series(1, v) from small where id < 10
%%
select unnest(array[1, 2, 3]), generate_series(1, 2), v from small
%%
select id, generate_series(1, 3) + 1 from small
%%
select generate_series(1, generate_series(1, 3)) from tiny
%%
select generate_series(1, generate_series(1, 3)), generate_series(1, 4) from tiny
%%
select abs(generate_series(1, generate_series(1, x) + 1)) from tiny
%%
select id, generate_series(1, 3) g from small order by id
%%
select id, generate_series(1, 3) g from small order by g
%%
select id, generate_series(1, 3) g from small order by v limit 5
%%
select id, generate_series(1, 3) g from small order by id, g limit 5
%%
select id, generate_series(1, 3) + 1 g from small order by g desc, id
%%
select generate_series(1, 3) from small limit 4
%%
select distinct generate_series(1, 3) from small
%%
select distinct v, generate_series(1, 3) g from small order by v
%%
select distinct on (v) v, generate_series(1, 3) from small
%%
select v, count(*), generate_series(1, 2) from small group by v
%%
select v, generate_series(1, count(*)) from small group by v
%%
select generate_series(1, 3) g, count(*) from small group by g
%%
select generate_series(1, 3) g, count(*) from small group by 1 order by 1
%%
select v, generate_series(1, 3) g, sum(id) from small group by v, g
%%
select count(*), generate_series(1, 3) from small
%%
select v, count(*) from small group by v having count(*) > 1 order by generate_series(1, 2)
%%
select id, rank() over (order by v), generate_series(1, 2) from small
%%
select id, generate_series(1, rank() over (order by v)) from small
%%
select sum(id) over (partition by v) + generate_series(1, 2) from small order by 1
%%
select count(*) from (select generate_series(1, v) from small) q
%%
select g from (select id, generate_series(1, 3) g from small) q where g = 2
%%
select g from (select id, generate_series(1, 3) g from small) q where id = 2
%%
select q.g, m.id from (select generate_series(1, 3) g) q join mid m on m.id = q.g
%%
select id from small where id in (select generate_series(1, 5))
%%
select id from small where v = any (select unnest(array[1, 2]))
%%
select (select generate_series(1, 1)) from tiny
%%
select s.id, q.g from small s, lateral (select generate_series(1, s.v) g) q
%%
select * from tiny t left join lateral (select generate_series(1, t.x) g) q on q.g = t.y
%%
select unnest(array_agg(id)) from small group by v
%%
select jsonb_each('{"a": 1}'::jsonb) from tiny
%%
select (jsonb_each('{"a": 1}'::jsonb)).key from tiny
%%
select regexp_split_to_table(c, ',') from big where id < 10
%%
insert into tiny select generate_series(1, 3), 4
%%
with q as (select generate_series(1, 3) g) select a.g, b.g from q a, q b
%%
select case when x > 1 then x end, unnest(array[x, y]) from tiny order by y
%%
select pg_stat_get_progress_info('zap')
%%
select (pg_stat_get_progress_info('VACUUM')).pid
