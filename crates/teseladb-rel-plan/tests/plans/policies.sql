set role = plain034;
select id from guarded
%%
set role = plain034;
select id, note from guarded where id = 7
%%
set role = plain034;
select id from guarded union all select id from guarded_too
%%
set role = plain034;
select id, owner from guarded where id > 900 union all select id, owner from guarded_too where note like 'n1%'
%%
set role = plain034;
select id from guarded union select id from guarded_too
%%
set role = plain034;
select * from (select id, note from guarded union all select id, note from guarded_too) u where id = 40
%%
set role = plain034;
select t.x, g.note from tiny t left join guarded g on g.id = t.x
%%
set role = plain034;
select g.id from guarded g join guarded_too o on o.id = g.id where o.level = 1
%%
set role = plain034;
select * from small where exists (select 1 from guarded g where g.id = small.id and g.note <> 'n5')
%%
set role = plain034;
select id from guarded union all select id from guarded_too union all select x from tiny order by 1 limit 5
%%
set role = plain034;
select count(*) from (select level from guarded union all select v from small) u group by level
