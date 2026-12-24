select a, count(*) from big group by a
%%
select a, count(*) from mid group by a
%%
set enable_indexscan = off; set enable_bitmapscan = off;
select id from big where b < 5
%%
select id from big where f < 500
%%
set enable_indexscan = off; set enable_bitmapscan = off;
select id from big where b < 5 limit 3
%%
select id, n from big order by f, id
%%
set enable_nestloop = off; set enable_mergejoin = off;
select big.id, mid.id from big join mid on big.a = mid.a
%%
set enable_nestloop = off; set enable_mergejoin = off;
select big.id, mid.id from big join mid on big.a = mid.a limit 5
%%
select a, id from big order by f for update
%%
select id, (select sum(a) from big where c > 'c2') from small
%%
select a, string_agg(c, ',') from big group by a
%%
select count(*) from (select a from big order by n limit 10) x
%%
select a, count(*) from big group by a having count(*) > 3 order by 2
%%
set enable_nestloop = off; set enable_hashjoin = off; set enable_indexscan = off; set enable_material = off;
select x.id, y.id from big x join big y on x.a = y.a
