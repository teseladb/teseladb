select * from big
%%
set enable_bitmapscan = off;
select id, c from big where a = 7 and n < 3000 order by n
%%
set enable_bitmapscan = off;
select a, count(*), sum(n) from big where id < 500 group by a having count(*) > 2 order by 2
%%
select distinct v from small
%%
select x, y from tiny where x is not null order by y desc nulls last limit 2
%%
set enable_bitmapscan = off;
select id from big where id in (1, 5, 9) and b is not null
%%
select 1 + 2, 'a'::text
%%
set enable_bitmapscan = off;
update big set a = a + 1 where id = 5 returning id, a
%%
delete from small where v = 3
%%
insert into tiny values (1, 2), (3, 4)
%%
set enable_bitmapscan = off;
select k from wide where p = 3 and q > 100 for update
%%
select a, c from keyed where a = 7 and d = 3
%%
select a from keyed where a = 7 and c is null
%%
select d from keyed where c > 40 and d = 5
