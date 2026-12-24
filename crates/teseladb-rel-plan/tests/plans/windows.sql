select id, row_number() over (order by a) from mid
%%
select id, rank() over (partition by a order by big_id) from mid
%%
select id, sum(v) over () from small
%%
select id, sum(v) over (partition by v) from small
%%
select id, sum(v) over (order by id rows between 2 preceding and 3 following) from small
%%
select id, sum(v) over (order by id rows between 2 preceding and 1 preceding) from small
%%
select id, count(*) over (order by v range between unbounded preceding and unbounded following) from small
%%
select id, count(*) over (partition by v order by id groups between current row and 2 following) from small
%%
select id, count(*) over (order by id rows between current row and (select 3) following) from small
%%
select id, avg(v) over (order by id range between 2 preceding and 5 following) from small
%%
select row_number() over (order by a), rank() over (order by a), dense_rank() over (order by a) from mid
%%
select row_number() over (order by a), sum(id) over (order by a), sum(id) over (partition by a), rank() over (order by big_id, a) from mid
%%
select ntile(4) over w, lag(id, 1) over w, lead(id) over (order by a) from mid window w as (partition by a order by id)
%%
select ntile(4) over w1, cume_dist() over w2, percent_rank() over w2 from small window w1 as (order by v), w2 as (order by v desc nulls last)
%%
select a, count(*), rank() over (order by count(*) desc) from mid group by a
%%
select a, sum(count(*)) over (partition by a % 5) from mid group by a having count(*) > 3 order by a
%%
select id, row_number() over (order by a) r from mid order by r desc
%%
select id, row_number() over (order by a) r from mid order by a, id limit 10
%%
select distinct a, rank() over (partition by a) from mid
%%
select id, row_number() over (order by id) from big limit 10
%%
select id, row_number() over (partition by a order by n) from big order by a, n limit 10
%%
select * from (select id, row_number() over (order by id) r from big) s where r < 10
%%
select * from (select id, row_number() over (order by id) r from big) s where r = 3
%%
select id from (select id, row_number() over (order by id) r from big) s where 5 >= r
%%
set enable_bitmapscan = off;
select * from (select id, a, rank() over (partition by a order by id) r from big) s where r <= 2 and a = 7
%%
select * from (select id, a, rank() over (partition by a order by id) r from big) s where r <= 2 and id = 7
%%
select * from (select id, count(*) over (order by id rows between current row and unbounded following) c from small) s where c > 3
%%
select * from (select id, count(*) over (partition by v) c from small) s where c = 3
%%
select * from (select id, count(*) over (order by id rows between unbounded preceding and current row exclude current row) c from small) s where c < 3
%%
select * from (select id, count(v) over (order by id rows between unbounded preceding and current row exclude current row) c from small) s where c < 3
%%
select * from (select id, row_number() over (order by v) r, rank() over (order by w) k from small) s where r < 5 and k < 7
%%
select * from (select id, row_number() over (order by v) r, sum(id) over (order by w) k from small) s where r < 5 and k < 7
%%
select * from (select id, row_number() over (order by v)::int4 r from small) s where r < 5
%%
select * from (select id, row_number() over (order by id) r from small) s join tiny t on t.x = s.r
%%
select t.x, (select row_number() over (order by s.id) from small s where s.v = t.x limit 1) from tiny t
%%
select id, sum(v) over (partition by 1 order by v, v) from small
%%
select id, sum(v) filter (where id > 3) over (order by id) from small
%%
select id, sum(v + 1) over (partition by w || 'x' order by v * 2) + 1 from small
%%
select x.id, count(*) over (partition by x.a) from big x join mid y on x.id = y.big_id
%%
select id, first_value(w) over (partition by v order by id), last_value(w) over (partition by v order by id rows between unbounded preceding and unbounded following) from small
%%
select id, row_number() over (order by random()) from small
%%
select id, random(), row_number() over (order by v) from small order by id
