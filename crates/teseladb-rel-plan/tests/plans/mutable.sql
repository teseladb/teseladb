select id || ' sec' from small
%%
select ' sec' || id from small
%%
select t || ' sec' from (select true t, id from small offset 0) q
%%
select now || ' at ' from (select now(), id from small offset 0) q
%%
select ' at ' || day from (select current_date as day, id from small offset 0) q
%%
select id || ' sec' || b from big where id || ' sec' = '5 sec'
