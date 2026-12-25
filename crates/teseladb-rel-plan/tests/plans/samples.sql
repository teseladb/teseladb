select * from big tablesample bernoulli (10)
%%
select * from big tablesample system (10)
%%
select * from big tablesample system (0.5) repeatable (7) where a = 3
%%
select * from big tablesample bernoulli (200)
%%
select count(*) from big s tablesample system (25) join mid on mid.a = s.a
%%
select * from small s, lateral (select * from tiny tablesample bernoulli (s.v)) t
%%
select * from small s, lateral (select count(*) from tiny tablesample system (s.v) repeatable (s.id)) t
%%
select * from spread tablesample system (20)
%%
select (select count(*) from small tablesample bernoulli (50)) from tiny
%%
select t.x, u.v from tiny t join (select a, id as v from big union all select id, p from piece tablesample bernoulli (0.01)) u
  on u.a = t.x where t.y = 3
%%
select t.x, u.v from tiny t left join lateral (select b, id as v from big union all select t.y, 5 union all
  select v, id from small tablesample system (1)) u on u.b = t.x where t.y = 3
%%
select * from big tablesample system_rows (100)
%%
select * from big tablesample system_rows (1000000) where a = 3
%%
select * from small tablesample system_rows (0)
%%
select * from big tablesample system_time (20)
%%
select * from big tablesample system_time (0)
%%
select * from tiny t, lateral (select * from big tablesample system_rows (t.x) where b = t.y) b
%%
select t.x, b.id from tiny t join big b tablesample system_time (12.5) on b.a = t.x
%%
select t.x, b.id from tiny t join big b tablesample system_rows (300) on b.a = t.x
%%
select t.x, u.v from tiny t join (select a, id as v from big union all select id, p from piece tablesample system_time (4)) u
  on u.a = t.x where t.y = 3
%%
select (select count(*) from big tablesample system_time (5) where b > t.x) from tiny t
