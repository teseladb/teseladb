select * from mid_of(3)
%%
select t from mid_of(3) where id < 100
%%
select m from mid_of(3) m
%%
select * from ids_of(2, 4)
%%
select b.id from big b, ids_of(1, 3) i where b.id = i
%%
select * from tiny t, lateral ids_of(t.x, t.y) i
%%
select * from tiny t left join lateral mid_of(t.x) m on true
%%
select * from counts_of(500) where n > 3
%%
select sum(n) from counts_of(10) c join tiny t on t.x = c.a
%%
select * from wide_ids() order by 1
%%
select * from any_rows(2) as r (k int, name text) where k > 5
%%
select * from atomic_ids(4)
%%
select * from whole_mid(2)
%%
select * from tiny t, lateral nested_ids(t.y) n
%%
select * from volatile_ids()
%%
select * from strict_ids(1)
%%
select * from one_id(1)
%%
select * from two_steps()
%%
select * from ids_of(1, 2) with ordinality
%%
select * from ids_of((random() * 5)::int, 3)
%%
select * from ids_of((select x from tiny limit 1), 3)
%%
select * from mid_union(4) where id > 10
%%
select * from rows from (ids_of(1, 2), wide_ids()) as r (a, b)
%%
select ids_of(1, 2)
%%
select or_other(x), or_seven(y) from tiny
%%
select k.id from keyed k, first_small(3) f where k.a = f.id for update of k
%%
update keyed k set b = f.v from first_small(3) f where k.a = f.id returning f, k.id
%%
select * from small where id in (select ids_of from ids_of(1, 2))
%%
update small set w = n.w from all_small() n where n.id = small.id returning n
%%
select n, n.v from all_small() n where n.id < 5
%%
delete from small using tiny t where t.x = small.id returning small.w, t.y
