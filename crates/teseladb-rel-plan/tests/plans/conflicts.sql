insert into keyed values (1, 2, 'x', 3, 4) on conflict (id) do nothing
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (id) do update set a = excluded.a + keyed.a, c = 5
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (b, a) do update set c = excluded.c where keyed.c > 3 and excluded.d < 4 returning id, keyed.c
%%
insert into keyed select id, v, w, v, id from small on conflict on constraint keyed_pkey do update set b = excluded.b
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (d) where c > 36 do nothing
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (lower(b)) do nothing
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (a, b collate "C" text_ops) do nothing
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict do nothing
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (id) do update set (a, c) = (select v, id from small where id = excluded.d)
%%
with n as (insert into keyed values (1, 2, 'x', 3, 4) on conflict (id) do update set a = 1 returning id) select * from n
%%
insert into keyed values (1, 2, 'x', 3, 4) on conflict (id) do select for update returning *
%%
set enable_bitmapscan = off;
select id from keyed where c > 36 and d = 30
%%
set enable_bitmapscan = off;
select id from keyed where c > 30 and d = 30
%%
set enable_bitmapscan = off;
select id from keyed where c is null and a = 5
%%
set enable_bitmapscan = off;
select id from keyed where c is null and a = 5 for update
%%
set enable_bitmapscan = off;
select id from keyed where c is null and a < 3
%%
set enable_bitmapscan = off;
select a from keyed where c is null order by a
%%
set enable_bitmapscan = off;
select k.id from keyed k join small s on k.d = s.id where k.a = 7 and s.v = 3
%%
set enable_bitmapscan = off;
select k.id from keyed k join tiny t on k.a = t.x where k.c is null and t.y = 10
%%
set enable_bitmapscan = off;
update keyed set b = 'q' where c is null and a = 5
%%
select id from keyed where lower(b) = 'b77'
