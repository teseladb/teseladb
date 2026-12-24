select * from measure
%%
select who, sum(val) from measure group by who
%%
select * from measure where at < 1500
%%
select * from measure where at = 1234
%%
select * from measure where at between 900 and 1100 and who = 3
%%
select * from measure where at > 5000
%%
select * from measure where at > 500 and at < 100
%%
select * from measure where at in (10, 2500)
%%
select * from measure where at = any ('{10, 20, null}'::int[])
%%
set enable_indexscan = off;
set enable_bitmapscan = off;
select * from measure where at = 10 or at = 1500
%%
set enable_bitmapscan = off;
select * from measure where at < 100 or at >= 2900
%%
select * from measure where at is null
%%
select * from measure where at <> 5
%%
select * from measure where at < 1000::int8
%%
select val, note from measure order by at
%%
select * from measure order by at desc limit 10
%%
select * from measure where at < 2000 order by at limit 5
%%
select * from measure where at >= 0 and at < 3000 order by at desc
%%
set enable_bitmapscan = off;
select * from measure order by who
%%
set enable_bitmapscan = off;
select * from measure order by who, at limit 20
%%
set enable_sort = off;
select who from measure where at >= 1000 and at < 3000 order by who
%%
select count(*) from measure
%%
select at, note from measure where val = 3
%%
select measure from measure where at < 10
%%
select tableoid, ctid, at from measure where at < 10
%%
-- params (int) (1500)
select * from measure where at < $1
%%
-- params (int, int) (10, 20)
select * from measure where at = $1 and who = $2
%%
select * from measure where at < extract(epoch from '1970-01-01 00:20:00+00'::text::timestamptz)::int
%%
select * from measure where at = (select min(v) from small)
%%
select * from place where kind = 'a'
%%
select * from place where kind in ('b', 'c')
%%
select * from place where kind is null
%%
select * from place where kind is not null
%%
select * from place where kind <> 'a'
%%
select * from place where kind <> 'b' and kind <> 'c'
%%
select * from place where kind > 'a'
%%
select * from place where kind <= 'b' order by kind
%%
select * from place where kind = 'z'
%%
select * from place where not (kind = 'a')
%%
select * from spread where id = 77
%%
select * from spread where id in (1, 2, 3)
%%
select * from spread where id < 10
%%
select * from grid where a = 5
%%
select * from grid where a = 10
%%
select * from grid where a = 10 and b < 50
%%
select * from grid where a >= 10 and b = 7
%%
select * from grid where a < 10 and b > 3
%%
select * from grid where a > 12
%%
select * from grid where b = 7
%%
select * from grid where a in (3, 15) and b in (1, 60)
%%
select * from nested
%%
select * from nested where a < 50 and b = 3
%%
select * from nested where b = 1
%%
select * from nested where a >= 100
%%
select a, c from nested where b = 9
%%
-- params (int) (3)
select * from nested where b = $1
%%
select nested, a from nested where a > 150
%%
select * from flags where f
%%
select * from flags where not f
%%
select * from flags where f is not true
%%
select * from flags where f is unknown
%%
select * from flags where f is not unknown
%%
select * from empty_parts
%%
select * from elder
%%
set enable_bitmapscan = off;
select * from only elder where id < 10
%%
select * from elder where id < 100
%%
set enable_bitmapscan = off;
select * from elder where id = 700
%%
select * from elder where name = 'y600'
%%
select elder from elder where id > 1900
%%
select * from younger where extra = 1
%%
select id from elder order by id limit 3
%%
select e.id, y.extra from elder e, younger y where e.id = y.id and y.extra = 2
%%
set constraint_exclusion = on;
select * from youngest where id < 500
%%
set constraint_exclusion = off;
select * from elder where id < 500
%%
select m.at, s.v from measure m join small s on m.at = s.id
%%
set enable_hashjoin = off;
set enable_mergejoin = off;
set enable_bitmapscan = off;
select m.at, s.v from small s join measure m on m.at = s.id where s.v = 3
%%
select m.at, s.v from small s left join measure m on m.at = s.id and m.val = 2
%%
select m.at, s.v from measure m left join small s on m.at = s.id where m.at < 1200
%%
select * from measure m where exists (select from small s where s.id = m.who) and at < 100
%%
select a.at, b.kind from measure a, place b where a.who = b.id and b.kind = 'a' and a.at < 1000
%%
select a.at, b.at from measure a, measure b where a.at = b.at and a.val = 1
%%
set enable_partition_pruning = off;
select * from measure where at < 500
%%
set enable_bitmapscan = off;
select * from measure where who = (select x from tiny limit 1) and at < 2000
%%
select distinct who from measure
%%
select who, count(*) from measure where at < 2000 group by who order by who
%%
select id, v from small union all select id, a from mid
%%
select * from (select id, v from small union all select id, a from mid) u where id = 5
%%
select id from small union all select x from tiny union all select at from measure
%%
select * from (select id, v from small union all select x, null from tiny) u order by id limit 5
%%
select x from (select id as x from small union all select 7) u where x > 3
%%
select s.id, u.x from small s, lateral (select a as x from mid where mid.a = s.v union all select s.id) u where s.id < 4
%%
select id from (select id, 'k' as k from small union all select x, 'j' from tiny) u where k = 'j'
%%
select u.id, m.val from (select id from small union all select x from tiny) u join measure m on m.at = u.id
%%
select max(id) over () from (select id from small union all select x from tiny) u
%%
delete from measure where at = 5
%%
delete from measure where at < 1500
%%
update measure set val = val + 1 where at < 1500
%%
set enable_bitmapscan = off;
update measure set at = at + 1 where who = 3 returning at, note
%%
update nested set c = b + 1 where a > 90 returning *
%%
update nested set b = 1 where a = 120
%%
delete from measure where at > 10 and at < 5
%%
update measure m set val = s.v from small s where s.id = m.at returning m.at, s.v
%%
set enable_bitmapscan = off;
delete from elder where id < 5
%%
set enable_bitmapscan = off;
update elder set name = 'x' where id > 990 returning id, tableoid
%%
update younger set name = 'x', extra = 1 where id = 1500
%%
delete from measure using place where at = id and kind = 'a'
%%
insert into measure select n, 1, 2, 'x' from generate_series(1, 5) n
%%
insert into measure values (1, 2, 3, 'x') returning at
%%
select * from measure where at < 1500 for update
%%
select e.id from elder e, small s where e.id = s.id for update of e
%%
set enable_bitmapscan = off;
select * from elder where id < 10 for share
