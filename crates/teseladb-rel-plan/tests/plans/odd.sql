select id from odd where same = 7
%%
select id from odd where same <> 8
%%
select id from odd where same = null
%%
select id from odd where empty = 1
%%
select id from odd where empty <> 1
%%
select id from odd where few = 9
%%
select id from odd where part <> 9
%%
select id from odd where skew = 5
%%
select id from odd where id <> 5
%%
select id from odd where skew <> part
%%
select id from odd where skew = (select x from one)
%%
select id from odd where b <> true
%%
select id from odd where col = 'red'
%%
select id from odd where col = 'blue'
%%
select id from odd where u = '00000000-0000-0000-0000-0000000003d1'
%%
select id from odd where bits = B'0000000001'
%%
select id from odd where same > 7
%%
select id from odd where same > 3
%%
select id from odd where empty < 1
%%
select id from odd where empty >= 1
%%
select id from odd where few < 2
%%
select id from odd where two < 0
%%
select id from odd where skew >= 1 and skew <= 3
%%
select id from odd where part > 100 and part < 50
%%
select id from odd where id <= 1
%%
select id from odd where at < '2020-03-01 00:00+00'
%%
select id from odd where at < 'infinity'
%%
select id from odd where day > '-infinity'
%%
select id from odd where long < '10 hours'
%%
select id from odd where hour > '20:00'
%%
select id from odd where num < 100
%%
select id from odd where f < 10
%%
select id from odd where f >= 'infinity'
%%
select id from odd where small < 100
%%
select id from odd where raw > '\x0000a000'
%%
select id from odd where t < 'a'
%%
select id from odd where nm < 'n5'
%%
select id from odd where bp < 'b5'
%%
select id from odd where b < true
%%
select id from odd where u < '00000000-0000-0000-0000-000000100000'
%%
select id from odd where mac < '08:00:2b:05:00:00'
%%
select id from odd where o < 5000
%%
select id from odd where o > 19000
%%
select id from odd where c < 'F'
%%
select id from odd where j = '{"k": 10}'
%%
select id from odd where col < 'green'
%%
select id from odd where col > 'green'
%%
select id from odd where money < '100'
%%
select id from odd where ctid < '(5,1)'
%%
select id from odd where tableoid = 1259
%%
select id from odd where id::int8 < 100
%%
select id from odd where id > same
%%
select id from odd where empty is null
%%
select id from odd where empty is not null
%%
select id from odd where part is null
%%
select id from odd where part is not null
%%
select id from odd where id is null
%%
select id from odd where id is not null
%%
select id from odd where none is null
%%
select id from odd where not b
%%
select id from odd where b is false
%%
select id from odd where b is not unknown
%%
select id from odd where (id > 5) is unknown
%%
select id from odd where (part > 9) is not false
%%
select id from odd where id % 10 is null
%%
select id from odd where (id % 10) = 3
%%
select id from odd where lower(t) < 'pre01'
%%
select id from odd where same + two = 8
%%
select id from odd where lower(t) like 'pre01%'
%%
select id from odd where ctid is null
%%
select id from odd where not (skew < 500)
%%
select id from odd where null::bool
%%
select id from odd where same = any ('{7,8}')
%%
select id from odd where skew = any ('{1,2,3}')
%%
select id from odd where skew <> any ('{1,2}')
%%
select id from odd where skew = any ('{}')
%%
select id from odd where skew = any (null::int[])
%%
select id from odd where skew = any ('{1,null}')
%%
select id from odd where skew <> all ('{1,null}')
%%
select id from odd where id = any (arr)
%%
select id from odd where id <> all (arr)
%%
select id from odd where id > any (arr)
%%
select id from odd where 3 = any (arr)
%%
select id from odd where 3 = any (none)
%%
select id from odd where id = any (array[same, two, 9])
%%
select id from odd where id <> all (array[same, two, 9])
%%
select id from odd where id = any (array[1, null, two])
%%
select id from odd where part not in (1, 2, 3, 4, 5, 6, 7, 8, 9, 12)
%%
select id from odd where 'zz' = any (words)
%%
select id from odd where t = any (words)
%%
select id from odd where id = any ((select arr from other where id = 3)::int[])
%%
select id from odd where f = any ('{1,2}'::float4[])
%%
select id from odd where arr @> '{3}'
%%
select id from odd where arr @> '{3,4}'
%%
select id from odd where arr @> '{99999}'
%%
select id from odd where arr && '{1,2,3}'
%%
select id from odd where arr && '{}'
%%
select id from odd where arr && '{3990}'
%%
select id from odd where arr <@ '{1,2,3,4,5,6}'
%%
select id from odd where arr <@ '{}'
%%
select id from odd where arr <@ '{1,2,3,null}'
%%
select id from odd where arr = '{}'
%%
select id from odd where arr = '{1,1,1}'
%%
select id from odd where arr <> '{}'
%%
select id from odd where arr < '{3}'
%%
select id from odd where arr > '{3}'
%%
select id from odd where none @> '{1}'
%%
select id from odd where '{3}' <@ arr
%%
select id from odd where '{1,2,3}' && arr
%%
select id from odd where words && '{w1,w150}'
%%
select id from odd where arr @> array[two]
%%
select id from odd where arr[1] = 3
%%
select id from odd where arr[1] < 3
%%
select id from odd where array_length(arr, 1) = 3
%%
select id from odd where cardinality(arr) > 2
%%
select id from odd where r <> int4range(5, 10)
%%
select id from odd where r && int4range(1, 3)
%%
select id from odd where r < int4range(5, 11)
%%
select id from odd where er = 'empty'
%%
select id from odd where er @> 'empty'::int4range
%%
select id from odd where dr @> date '2020-06-01'
%%
select id from odd where dr >> daterange('2020-06-01', '2020-07-01')
%%
select id from odd where dr <@ daterange('2020-06-01', null)
%%
select id from odd where dr <@ daterange(null, '2020-06-01')
%%
select id from odd where dr &< daterange('2020-06-01', '2020-07-01')
%%
select id from odd where dr @> daterange(null, '2020-06-05')
%%
select id from odd where dr = daterange(null, null)
%%
select id from odd where nr @> 100::numeric
%%
select id from odd where nr <@ numrange(100, 200)
%%
select id from odd where nr @> numrange(100, 101)
%%
select id from odd where nr = 'empty'
%%
select id from odd where nr <@ 'empty'
%%
select id from odd where nr @> 'empty'::numrange
%%
select id from odd where nr < numrange(100, 200)
%%
select id from odd where nr >= numrange(100, 200)
%%
select id from odd where isempty(nr)
%%
select id from odd where nr && null
%%
select id from odd where nr && 'empty'
%%
select id from odd where (same, id) > (7, 3900)
%%
select id from odd where id < 100 or id > 3900
%%
select id from odd where id > 100 and id > 200
%%
select id from odd where nm like 'n1%'
%%
select id from odd where nm ~~* 'N1%'
%%
select a.id, b.id from odd a join other b on a.same <> b.same
%%
select a.id, b.id from odd a join other b on a.empty = b.id
%%
select a.id, b.id from odd a join other b on a.t = b.t
%%
select a.id, b.id from odd a join other b on a.id >= b.id
%%
select a.id, b.id from odd a join other b on a.id % 10 = b.id % 10
%%
select a.id, b.id from odd a join other b on a.arr && b.arr
%%
select a.id, b.id from odd a join other b on a.arr @> b.arr
%%
select a.id, b.id from odd a join other b on a.arr = b.arr
%%
select a.id, b.id from odd a join other b on a.id = any (b.arr)
%%
select a.id, b.id from odd a join other b on a.id = b.id and a.id < 100
%%
select a.id, b.id from odd a join other b on a.nm = b.t
%%
select a.id, b.id from odd a join other b on a.id is not distinct from b.id
%%
select a.id from odd a join one o on a.skew = o.x
%%
select * from one where x <> 3 and y is not null
%%
select a.id from odd a where not exists (select 1 from one o where a.id = o.x)
%%
select * from hollow where x = 3
%%
select * from hollow where x <> 3 and y is not null
%%
select x, count(*) from hollow group by x
%%
select a.id from odd a join unseen o on a.id = o.x
%%
select * from unseen where x < 3
%%
select * from unseen where x <> 3 and y is not null
%%
select a.id from odd a where exists (select 1 from unseen o where a.same = o.x)
%%
select x.id from odd x, odd y where x.r = y.r
%%
select x.id from odd x join odd y on x.at < y.at
%%
select a.id from odd a where exists (select 1 from other b where a.skew = b.skew)
%%
select a.id from odd a where not exists (select 1 from other b where a.part = b.part and b.id < 50)
%%
select a.id from odd a where a.part in (select skew from other where same = 7)
%%
select a.id from odd a left join other b on a.part = b.part where b.id is null
%%
select a.id from other b left join odd a on a.skew = b.skew and a.t < 'pre02'
%%
set enable_hashjoin = off; set enable_nestloop = off;
select a.id from odd a join other b on a.part = b.part
%%
set enable_hashjoin = off; set enable_nestloop = off;
select a.id from odd a left join other b on a.skew = b.id order by a.skew desc
%%
set enable_mergejoin = off; set enable_nestloop = off;
select a.id from other b join odd a on a.arr = b.arr
%%
set enable_mergejoin = off; set enable_nestloop = off;
select a.id from other b join odd a on a.empty = b.id
%%
select same, count(*) from odd group by same
%%
select empty, count(*) from odd group by empty
%%
select few, count(*) from odd group by few
%%
select b, count(*) from odd group by b
%%
select id % 10, count(*) from odd group by id % 10
%%
select same + two, count(*) from odd group by same + two
%%
select arr, count(*) from odd group by arr
%%
select er, count(*) from odd group by er
%%
select abs(skew), count(*) from odd group by abs(skew)
%%
select b is null, count(*) from odd group by b is null
%%
select coalesce(few, 0), count(*) from odd group by coalesce(few, 0)
%%
select same::text, count(*) from odd group by same::text
%%
select same, count(*) from odd where id < 50 group by same
%%
select a.skew, b.skew, count(*) from odd a join other b on a.id = b.id group by 1, 2
%%
select unnest(arr), count(*) from odd group by 1
%%
select id, unnest(arr) from odd
%%
select * from odd, unnest(odd.arr) u
%%
select * from odd, unnest(odd.none) u
%%
select 1, count(*) from odd group by 1
%%
select x.s from (select skew as s from odd limit 1000) x where x.s = 1
%%
with x as materialized (select skew s, part p from odd) select * from x where s = 1 and p > 5
%%
select * from (values (1), (2), (null)) v(a) where a = 1
%%
select min(at), max(at) from odd
%%
select max(empty) from odd
%%
set enable_seqscan = off;
select id from odd where same + two = 8 and id = 5
%%
set enable_seqscan = off;
select id from odd where f is null
%%
set enable_seqscan = off;
select id from odd where part < 100
%%
set enable_seqscan = off;
select id from odd where skew in (4, 8, 12, 16) and same = 7
%%
set enable_seqscan = off;
select id from odd where skew is null
%%
set enable_seqscan = off;
select id from odd where dr @> date '2020-06-01'
%%
set enable_seqscan = off;
select id from odd where skew = any (array[two, 8])
%%
set enable_seqscan = off;
select id from odd where same + two > 7 and id = 5
%%
set enable_seqscan = off;
select id from odd where id = 9 and same + two is not null
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr @> '{3}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr @> '{3,4,5}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr && '{1,2,3}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr @> null
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr <@ '{1,2}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr = '{1,2,3}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where id between 100 and 1000
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where skew = 8
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr @> '{3}' and arr && '{8,9}'
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
select id from odd where arr @> array[two]
%%
set enable_seqscan = off;
set enable_hashjoin = off; set enable_mergejoin = off;
select a.id from other b join odd a on a.skew = b.skew
%%
set enable_seqscan = off;
set enable_hashjoin = off; set enable_mergejoin = off;
select a.id from other b join odd a on b.arr <@ a.arr
%%
set enable_seqscan = off;
select id from odd order by f
%%
set enable_seqscan = off; set enable_indexscan = off; set enable_indexonlyscan = off;
set enable_hashjoin = off; set enable_mergejoin = off;
select a.id from other b join odd a on a.id = b.id where b.t < 'pre01'
%%
insert into lost (id) values (1)
%%
insert into lost (id, label, tag) values (1, 'a', 'b')
%%
insert into lost (kept, id) select t, id from odd
%%
insert into lost (id, label) select id, null from other
%%
insert into lost default values
%%
update lost set kept = 'x', id = 5 where id = 3
%%
update lost set label = 'x' from other where other.id = lost.id returning lost.*, other.t
%%
update lost set kept = o.t from other o join one on one.x = o.id where o.id = lost.id returning o.t || one.y, o.d
%%
delete from lost using other o where o.id = lost.id returning lost.id, o.*
%%
merge into lost using other o on o.id = lost.id when matched and o.same > 3 then update set kept = o.t, id = lost.id + 1 when matched then delete when not matched and o.d > 9 then insert (label, id) values (o.t, o.id)
%%
merge into lost using (select id, max(t) t from other group by id) o on o.id = lost.id and o.t <> 'x' when not matched by source then update set kept = 'none' when not matched then insert (id) values (o.id) returning merge_action(), o.t, lost.id
%%
insert into lost_too values (1, 'a') returning id, label
%%
select o.id from other o, one where o.id = one.x for update of one
%%
select id from odd where part = 9 and part is not null for share
%%
update odd set same = 1 where part = 9 and part is not null
%%
select a.k from rare a, rare_too b where a.m = b.m
%%
select a.k from rare a where exists (select from rare_too b where a.m = b.m)
%%
select k from rare where mac < '7f:80:00:00:00:00:00:00'
%%
select k from rare where mac < '7f:06:01:02:03:04:05:07'
%%
select k from rare where mac > '80:03:01:02:03:04:05:07'
%%
select k from rare where mac between '20:03:01:02:03:04:05:07' and '90:03:01:02:03:04:05:07'
%%
select k from rare where code < 'C'
%%
select k from rare where code < 'M'
%%
select k from rare where code >= 'T'
%%
select k from rare where code = ''
%%
select k from rare where wide = 'x'
%%
select k from rare where v > 100 and wide = 'x'
%%
select k from rare where k % 300 = 4 and wide = 'x'
%%
select x from dark where x = 7
%%
select x from dark where x between 7 and 12
%%
select a.k, b.k from rare a, rare_too b where a.k = b.k group by grouping sets ((a.k, b.k), (a.k), (b.k, b.w))
%%
select a.k, b.k, count(*) from rare a, rare_too b where a.k = b.k and b.w = 3 group by rollup (a.k, b.k, a.v)
%%
select b.w, a.k, count(*) from rare_too b, rare a where a.k = b.k group by cube (b.k, a.k, b.w)
%%
select * from one where (x, x) in (select a.k, b.k from rare a, rare_too b where a.k = b.k)
%%
select x from (select a.k x, b.k y from rare a, rare_too b where a.k = b.k union select id, d from other) u
%%
select a.v, b.w, count(*) from rare a, rare_too b where a.v = b.w group by grouping sets ((a.v, b.w), (a.v, b.k))
%%
select a.v, b.w from rare a, rare_too b where a.v = b.w and a.k = b.k group by grouping sets ((a.v, b.w), (b.w, a.v, a.code), ())
%%
select a.v, b.w from rare a, rare_too b where a.v = b.w group by cube (b.w, a.v)
%%
select x from one where (x, x) in (select a.v, b.w from rare a, rare_too b where a.v = b.w)
%%
select o.id from odd o where (o.id, o.same) in (select a.v, b.w from rare a, rare_too b where a.v = b.w)
%%
select a.v from rare a join rare_too b on a.v = b.w, lateral (select count(*) from other o where o.id between a.v and b.w) x
