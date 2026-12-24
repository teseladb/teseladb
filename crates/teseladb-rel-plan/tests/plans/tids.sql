delete from small where current of c
%%
update big set a = 1 where current of c returning id
%%
set enable_tidscan = off;
delete from small where current of c
%%
select id from big where ctid = '(0,1)'
%%
select id from big where '(0,1)' = ctid and a = 3
%%
select id from big where ctid = any (array['(0,1)', '(0,2)', '(3,1)']::tid[])
%%
select id from big where ctid = '(0,1)' or ctid = '(5,1)'
%%
select id from big where (ctid = '(0,1)' and a = 1) or ctid = '(5,1)'
%%
select id from big where ctid = '(0,1)' or a = 3
%%
select id from big where ctid > '(5,0)'
%%
select id from big where ctid >= '(5,0)' and ctid < '(7,0)' and a = 3
%%
set enable_tidscan = off;
select id from big where ctid > '(5,0)'
%%
select a.id from small a join big b on a.ctid = b.ctid where a.id < 3
%%
select t.x, l.id from tiny t, lateral (select id from big b where b.ctid = ('(0,' || t.x::text || ')')::tid) l
%%
select id from big where ctid = (select ctid from small where id = 3)
%%
select ctid from small where ctid <> '(0,1)'
