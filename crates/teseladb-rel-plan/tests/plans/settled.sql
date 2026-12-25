select a, b, c, d, count(*) from settled group by a, b, c, d
%%
select d, b, a from settled group by d, b, a order by d
%%
select a, c, d from settled group by a, c, d
%%
select a, d, b + 1 from settled group by a, b + 1, d
%%
select a, b, c + 1 from settled group by a, b, c + 1
%%
select e, c, g from settled group by e, c, g
%%
select e collate "en_US", c, g from settled group by e collate "en_US", c, g
%%
select f, g from settled group by f, g
%%
select g, d from settled where g < 0 group by g, d
%%
select a, b, c, d from settled group by grouping sets ((a, b, c, d), (a, b))
%%
select a, b, c from settled group by rollup (a, b, c)
%%
select a, b, ctid, d from settled group by a, b, ctid, d
%%
select a, b, c from one_null group by a, b, c
%%
select o.a, o.b, o.c from settled s left join one_null o on s.c = o.a group by o.a, o.b, o.c
%%
select s.a, s.b, s.c, s.d from one_null o left join settled s on s.c = o.a group by s.a, s.b, s.c, s.d
%%
select s.a, s.b, s.d, o.a, o.b from settled s join one_null o on s.c = o.c group by s.a, s.b, s.d, o.a, o.b
%%
select a, b from heirs group by a, b
%%
select a, b from only heirs group by a, b
%%
select a, b from split_key group by a, b
%%
select a, b, c, d from settled where a = 3 group by a, b, c, d order by d, a, b
%%
select s.a, s.b, s.d, (select count(*) from one_null o where o.b = s.d group by o.a, s.d, o.c limit 1) from settled s group by s.a, s.b, s.d
%%
select distinct a, b, c, d from settled
%%
select distinct a, b from settled where a = b
%%
select distinct a, b from settled where a = 3 and b = 4
%%
select distinct c, d from settled where d = 2
%%
select distinct d, 1, g from settled where g = 3 and d = 2
%%
select distinct on (a, b) a, b, c from settled where a = b order by a, b, c
%%
select distinct on (d) d, c from settled where d = 2 order by d, c
%%
select distinct on (d) d, c from settled where d = 2
%%
select distinct b, a from settled order by a
%%
set enable_hashagg = off;
select distinct d, a, b from settled
%%
set enable_hashagg = off;
set enable_distinct_reordering = off;
select distinct b, a from settled
%%
set enable_hashagg = off;
select a, b, c, d, count(*) from settled group by d, c, b, a order by d
%%
select distinct a, count(*) from settled group by a, b, c
%%
select distinct s.a, o.a from settled s join one_null o on s.a = o.a
