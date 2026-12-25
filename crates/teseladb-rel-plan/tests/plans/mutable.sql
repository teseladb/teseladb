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
%%
select json_query(j, '$.a[0]') from found where t <> 'at'
%%
select json_value(j, '$.a ? (@ < $x)' passing 3 as x) from found
%%
select json_exists(j, '$.a ? (@.datetime() < $x)' passing date '2020-01-01' as x) from found where t <> ' at '
%%
select json_query(j, '$.a.time_tz()') from found where t <> ' at '
%%
select json_query(j, '$.a ? (@.datetime("HH24:MI") < "1:2".datetime("HH24:MI"))') from found
