set enable_bitmapscan = off;
select * from (select id, a from big where b = 3) s where s.a > 10
%%
select v.id, s.w from big_view v join small s on s.id = v.id where v.c = 'c7'
%%
select s.w, x.n from small s join (values (1, 'one'), (2, 'two'), (3, 'three')) x(id, n) on x.id = s.id
%%
select x.a + 1 from (values (7)) x(a)
%%
select id from big where a in (select v from small where w > 'w5')
%%
select id from small where id in (select big_id from mid)
%%
select id from small where id not in (select id from mid where a = 4)
%%
select id from small where v not in (select x from tiny)
%%
select id from small s where exists (select 1 from mid m where m.a = s.id and m.id > 500)
%%
select id from small s where not exists (select 1 from mid m where m.a = s.id)
%%
select id from small s where not exists (select 1 from mid m where m.big_id = s.id)
%%
select id from small s where exists (select 1 from tiny t where t.x = s.id) or v = 3
%%
select id from small where v = (select max(y) / 10 from tiny)
%%
select id, (select t.y from tiny t where t.x = s.id) from small s
%%
select id, (select count(*) from mid m where m.a = s.v) from small s where s.id < 20
%%
select id from big where id = (select min(x) from tiny)
%%
select id from big where b > all (select y from tiny where y is not null)
%%
select array(select x from tiny order by x), (select 5)
%%
select id from small where (id, v) = (select x, y from tiny limit 1)
%%
select id from small where v = any (select y from tiny where y > small.id)
%%
select id from small where exists (select 1 from tiny)
%%
with t as (select id, a from big where a = 5) select * from t where id < 100
%%
set enable_bitmapscan = off;
with t as materialized (select id, a from big where a = 5) select * from t where id < 100
%%
with t as (select a, count(*) n from mid group by a) select * from t t1 join t t2 on t1.a = t2.n
%%
with t as (select a, count(*) n from mid group by a) select * from small where exists (select 1 from t where t.a = small.id)
%%
with t as (select random() r) select r from t
%%
with t as (select x from tiny), u as (select t.x, s.w from t join small s on s.id = t.x) select * from u where x > 1
%%
select s.a, s.n from (select a, count(*) n from mid group by a) s where s.a < 5 and s.n > 3
%%
select m.id, s.n from mid m join (select a, count(*) n from big group by a) s on s.a = m.a
%%
select s.id from (select id from big order by a, n limit 10) s order by s.id
%%
select s.id from (select id, a from big order by a, n limit 10) s where s.a = 0
%%
select distinct s.b from (select distinct a, b from big) s
%%
select t.x, l.id from tiny t, lateral (select id from mid m where m.a = t.x order by m.id limit 3) l
%%
select t.x, l.n from tiny t left join lateral (select count(*) n from mid m where m.a = t.x) l on true
%%
set enable_bitmapscan = off;
select t.x, l.c from tiny t left join lateral (select b.c, t.y from big b where b.id = t.x offset 0) l on true
%%
select t.x, l.z from tiny t cross join lateral (select t.x + t.y as z) l where l.z > 11
%%
select * from tiny t left join (select id, v + 1 as v1, 5 as five from small) s on s.id = t.x
%%
select * from tiny t left join (select id, v + 1 as v1, 5 as five from small) s on s.id = t.x where s.five is null
%%
select g.i from generate_series(1, 20) g(i) where g.i % 2 = 0
%%
select g.i, s.w from generate_series(1, 5) g(i) join small s on s.id = g.i
%%
select t.x, g.i from tiny t, generate_series(1, t.y) g(i)
%%
select g.i, g.n from generate_series(5, 9) with ordinality g(i, n) order by g.n
%%
select f.x + 1 from abs(-5) f(x)
%%
select id, (select sum(m.id) from mid m where m.a = b.a) from big b where b.id < 4 order by 2
%%
select a, (select max(small.v) from small where small.id = mid.a) from mid group by a
%%
select a, count(*) from mid group by a having count(*) > (select min(x) from tiny)
%%
update small set w = (select t from mid where mid.id = small.id) where v = 2
%%
delete from small where id in (select x from tiny)
%%
select (select x from tiny t where t.x = (select count(*) from small where v = t.y)) from tiny limit 2
%%
select id from small limit (select 3)
%%
select s.id from (select id from small where v = 1 offset 0) s join (select id from mid offset 0) m on m.id = s.id
%%
select id from small where id in (1, 2, (select min(x) from tiny))
%%
set enable_bitmapscan = off;
select id from small s where v = 1 and exists (select 1 from mid m join big b on b.id = m.big_id where m.a = s.v and b.a = 3)
%%
select sum(q.n) from (select count(*) n from mid group by a) q
