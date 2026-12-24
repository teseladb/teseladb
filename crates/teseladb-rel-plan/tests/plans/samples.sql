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
