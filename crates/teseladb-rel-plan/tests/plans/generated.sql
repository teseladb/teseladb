select * from made where id = 5
%%
select twice from made where a = 3
%%
select id from made where twice = 10
%%
select id from made where twice < 0
%%
set constraint_exclusion = on;
select id from made where twice < 0
%%
select label, count(*) from made group by label
%%
select label, twice, count(*) from made group by grouping sets ((label), (twice))
%%
select s.id, m.twice, m.label from small s left join made m on m.id = s.id where s.id < 20
%%
select s.id from small s left join made m on m.id = s.id where m.label is null
%%
select m from made m where m.twice > 100 order by m.id limit 3
%%
select m.id, x.twice from made m, lateral (select n.twice from made n where n.a = m.a limit 1) x where m.id < 9
%%
select id from made where twice in (select v from small)
%%
select (select max(n.twice) from made n where n.a = m.twice) from made m where m.id < 4
%%
insert into made (id, a) values (9001, 4) returning id, twice, label
%%
insert into made (id, a) values (1, 4) on conflict (id) do update set a = excluded.twice where made.twice > 3 returning twice
%%
update made set a = twice + 1 where label = 'n3' returning old.twice, new.twice, label
%%
delete from made where twice = 6 returning label
%%
merge into made m using tiny t on m.id = t.x when matched and m.twice > 4 then update set a = t.y when not matched then insert (id, a) values (t.x, t.y)
%%
select * from made_parts where twice = 20
%%
select a from made_parts where twice is null
%%
select twice, sum(b) from made_parts where a < 50 group by twice
%%
update made_parts set b = twice where a = 7
%%
select twice from (select twice, a from made union all select twice, a from made_parts) u where twice < 8
%%
select kept from made where kept = 5
%%
select * from made_fixed t group by grouping sets (a, b, c, d, e, f) having c = 20
%%
select c, count(*) from made_fixed group by grouping sets (c, ()) having c = 20
%%
select a, c from made_fixed group by a, c having c = 20
%%
select b, d from made_fixed group by rollup (b, d) having d > 1 and b < 7
%%
select a, c from (select id as a, 10 + 10 as c from small) q group by grouping sets (a, c) having c = 20
%%
select a, c from (select id as a, v + 1 as c from small) q group by grouping sets (a, c) having c = 20 and a < 5
