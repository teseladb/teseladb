merge into small s using tiny t on t.x = s.id when matched then update set v = t.y
%%
merge into small s using tiny t on t.x = s.id when matched then delete
%%
merge into small s using tiny t on t.x = s.id when not matched then insert (id, v) values (t.x, t.y)
%%
merge into small s using tiny t on t.x = s.id when matched and s.v > 3 then update set v = s.v + t.y when matched then delete when not matched then insert values (t.x, t.y, 'x')
%%
merge into small s using tiny t on t.x = s.id when not matched by source then delete
%%
merge into small s using tiny t on t.x = s.id and t.y > 5 when matched then update set w = 'm' when not matched by source and s.v = 2 then update set w = 'n' when not matched by target then insert (id) values (t.x)
%%
merge into small s using tiny t on t.x = s.id when matched then do nothing when not matched then do nothing
%%
merge into small s using (values (1, 2), (500, 3)) u (k, n) on u.k = s.id when matched then update set v = u.n when not matched then insert (id, v) values (u.k, u.n)
%%
merge into small s using (select 1 as key) u on s.id = u.key when matched then update set v = 7 when not matched then insert values (u.key, 7, 'new')
%%
merge into small s using (select x, sum(y) as total from tiny group by x) u on s.id = u.x when matched then update set v = u.total::int when not matched then insert (id, v) values (u.x, 0)
%%
merge into small s using tiny t join mid m on m.id = t.x on s.id = m.a when matched then update set v = m.id when not matched by source and s.v < 2 then delete when not matched by source then do nothing
%%
merge into small s using tiny t on t.x = s.id when matched then update set v = t.y returning merge_action(), s.id, t.x, new.v, old.v
%%
merge into small s using tiny t on t.x = s.id when not matched by source then update set v = 0 when not matched then insert (id) values (t.x) returning merge_action(), s.*, t.*
%%
merge into small s using tiny t on t.x = s.id when matched and (select count(*) from mid where a = s.v) > 3 then delete
%%
-- params (int) (5)
merge into small s using (select $1::int as k) u on s.id = u.k when matched then update set v = $1 when not matched then insert (id) values (u.k)
%%
merge into small s using mid m on m.id = s.id when matched then update set v = m.a
%%
merge into small s using small t on t.id = s.id when matched then update set v = t.v when not matched then insert values (t.id, t.v, t.w)
%%
with u as (select x, y from tiny where y > 10) merge into small s using u on s.id = u.x when matched then update set v = u.y when not matched then insert (id, v) values (u.x, u.y)
%%
with m as (merge into small s using tiny t on t.x = s.id when matched then update set v = t.y returning s.id) select * from m
%%
merge into measure m using small s on s.id = m.at when matched then update set val = s.v
%%
merge into measure m using small s on s.id = m.at and m.at < 1000 when matched then update set who = s.v, at = s.id + 1 when not matched then insert (at, who) values (s.id, s.v)
%%
merge into measure m using tiny t on t.x = m.at when not matched by source and m.at < 100 then delete when matched then delete returning merge_action(), m.at, m.note, t.y
%%
merge into nested n using tiny t on t.x = n.a when matched and n.b = 2 then update set c = t.y when not matched then insert values (t.x, 1, 2)
%%
merge into measure m using tiny t on t.x = m.at and m.at > 10 and m.at < 5 when matched then delete
%%
merge into elder e using tiny t on t.x = e.id when matched then update set name = 'y' when not matched then insert (id) values (t.x)
%%
merge into small s using measure m on m.at = s.id when matched then update set v = m.who when not matched then insert (id, v) values (m.at, m.who)
