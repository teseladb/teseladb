-- An index on a condition itself, and the columns of a query that `GROUPING SETS` keeps apart.
select id from answers where b is true
%%
select id from answers where not c
%%
select id from answers where (b is true) = false and id < 100
%%
select x, y from (select id as x, id as y from big) t where x = 42 group by grouping sets (x, y)
%%
select x, y from (select a as x, n as y from big) t where x = 7 and y > 100 group by grouping sets (x, y)
%%
select x, y from (select id as x, id as y from big) t where x in (4, 5, 6) group by grouping sets (x, y)
%%
select x, y from (select id as x, id as y from big) t where x = 4 or x = 6 group by grouping sets (x, y)
%%
select x, y from (select id + 1 as x, id as y from answers) t where x = 42 group by grouping sets (x, y)
%%
select x, y from (select b as x, id as y from big) t where x is null and y < 50 group by grouping sets (x, y)
%%
select x, y from (select ctid as x, id as y from big) t where x = '(0,1)' group by grouping sets (x, y)
%%
select x, y, count(*) from (select id as x, a as y from big) t join small s on t.x = s.id group by grouping sets (x, y)
