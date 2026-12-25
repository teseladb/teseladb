select b.id, m.t from big b join mid m on b.id = m.big_id where m.a = 3
%%
select * from small s join tiny t on s.id = t.x
%%
select count(*) from big b, mid m, small s where b.id = m.big_id and m.a = s.id
%%
select b.id, s.w from big b left join small s on b.a = s.id
%%
set enable_bitmapscan = off;
select s.w, b.c from small s join big b on b.id = s.id where s.v = 4
%%
set enable_bitmapscan = off;
select s.w, count(b.id) from small s left join mid m on m.a = s.id left join big b on b.id = m.big_id where s.v < 3 group by s.w order by s.w
%%
select b.id from big b right join tiny t on b.id = t.x where t.y > 5
%%
select b.id from big b full join small s on b.a = s.id
%%
select b.id from big b full join small s on b.a = s.id where s.v = 1
%%
select b.id from big b full join small s on b.a = s.id where s.v = 1 and b.b > 300
%%
select t.x from tiny t left join small s on s.id = t.x where s.id is null
%%
select t.x, s.id from tiny t left join small s on s.id = t.x and s.v = 2 where t.y > 10
%%
select * from tiny a, tiny b where a.x < b.x
%%
select * from tiny a cross join tiny b
%%
set enable_hashjoin = off;
select b.id, m.t from big b join mid m on b.id = m.big_id
%%
set enable_hashjoin = off; set enable_mergejoin = off;
select b.id, m.t from big b join mid m on b.a = m.a and b.b = m.big_id
%%
set enable_hashjoin = off; set enable_nestloop = off;
select b.id, m.t from big b join mid m on b.a = m.a where m.id < 50
%%
set enable_hashjoin = off; set enable_nestloop = off;
select b.id, m.t from big b left join mid m on b.a + 1 = m.a and b.b = m.big_id
%%
set enable_hashjoin = off; set enable_nestloop = off;
select b.id, b.c, m.t from big b join mid m on b.c = m.t order by b.c desc
%%
select b.id, m.id, s.id, t.y from big b join mid m on b.id = m.big_id join small s on m.a = s.id join tiny t on t.x = s.v
%%
select b.id from big b join mid m on b.id = m.big_id join small s on s.id = b.id where s.id = 14
%%
select b.id, m.id from big b join mid m on b.id = m.big_id order by b.id limit 5
%%
select b.id, m.id from big b join mid m on b.n = m.big_id
%%
select w.k, s.w from wide w join small s on w.p = s.v and w.q = s.id
%%
set enable_bitmapscan = off;
select w.k, s.w, t.x from wide w, small s, tiny t where w.p = s.v and w.q = t.x and s.id = t.y
%%
select b.id from big b join small s on b.a = s.id and b.b > s.v where b.c = 'c1' or s.v = 3
%%
select count(*) from big b join wide w on b.id = w.k where w.body > 'a'
%%
select s.id, m.t from small s join mid m using (id) where id between 10 and 20
%%
select id, w, t from small full join mid using (id) where id > 5
%%
select a.id, b.id, c.id from small a left join (small b join small c on b.v = c.id) on a.v = b.id
%%
select a.id, b.id, c.id from small a left join small b on a.v = b.id left join small c on b.v = c.id
%%
select a.id, b.id, c.id from small a left join small b on a.v = b.id left join small c on c.id = a.id and b.v > 3
%%
select a.id, coalesce(b.v, 0) + c.id from small a left join small b on a.v = b.id join tiny t on true left join small c on c.id = b.v
%%
select 1 from small s join mid m on s.id = m.a and false
%%
select s.id from small s left join mid m on s.id = m.a and false
%%
select s.id from small s join mid m on 1 = 1 and s.id = m.a where current_user = 'x'
%%
select s.v, sum(m.id) from small s join mid m on s.id = m.a group by s.v having sum(m.id) > 3 order by 2 desc limit 3
%%
select distinct s.v from small s join mid m on s.id = m.a
%%
update small set v = m.a from mid m where m.id = small.id and m.a > 40
%%
select s.id from small s join mid m on s.id = m.a for update of s
%%
set enable_bitmapscan = off;
select b.id from big b join big c on b.id = c.id join big d on c.id = d.id where d.a = 5
%%
select b.id, c.id from big b join big c on b.a = c.a and b.n = c.n
%%
set enable_bitmapscan = off;
select b.id, m.id from big b join mid m on b.b = m.big_id and b.a = 5
%%
select b.id from big b join mid m on b.id = m.big_id + 1
%%
select b.id from big b join mid m on b.id + 0 = m.big_id join small s on s.id = m.id
%%
set enable_bitmapscan = off;
select t.x, b.id from tiny t left join big b on b.a = t.x and b.n > t.y
%%
select m.id, b.t from mid m left join mid b on b.id = m.a left join small s on s.id = b.big_id
%%
select m.id from mid m left join (big b left join small s on b.a = s.id) on b.id = m.big_id where m.a > 3
%%
select count(*) from tiny t left join small s on s.id = t.x left join wide w on w.p = s.id and w.q = t.y
%%
select x.id, y.w from small x, small y where x.id = y.id and x.v = 3 and y.v is not null
%%
select x.id from big x join big y using (id) join tiny t on t.x = y.a
%%
set enable_bitmapscan = off;
select x.id from big x, big y where x.id = y.id and x.id = 5
%%
select x.id from big x left join (big y join big z on y.id = z.id) on x.a = z.id where z.b is not null
%%
set enable_self_join_elimination = off;
select x.id, y.w from small x, small y where x.id = y.id and x.v = 3
%%
update small set v = y.v + 1 from small y where y.id = small.id
%%
select s.id, m.id from small s, mid m where (s.v = 3 and m.a = 7) or (s.v = 4 and m.a = 8)
%%
select s.id, m.id from small s join mid m on s.id = m.a where (s.v = 3 and m.a = 7) or (s.v = 4 and (m.a = 8 or m.a = 9 and s.w = 'w4'))
%%
select c.t, w.k from piece c join wide w on c.p = w.p and c.q = w.q
%%
select c.t, w.k, s.w from piece c join wide w on (c.p, c.q) = (w.p, w.q) join small s on s.id = c.s where s.v = 2
%%
set enable_bitmapscan = off;
select c.t, w.k from piece c join wide w on c.p = w.p and c.q = w.q where c.p = 3
%%
select c.t, w.k from piece c left join wide w on c.p = w.p and c.q = w.q where c.id < 100
%%
select b.id, b.a, b.c, count(*) from big b join small s on s.id = b.a group by b.id, b.a, b.c
%%
select w.p, w.q, w.k from wide w group by w.k, w.q, w.p
%%
select b.id, s.w from big b left join small s on b.a = s.id join tiny t on t.x = b.id join mid m on m.big_id = b.id
%%
select count(distinct a.v) from small a join small b on a.id = b.id
%%
select count(distinct b.v) from small a join small b on a.id = b.id
%%
select string_agg(a.w, ',' order by a.v) filter (where a.v > 3), max(b.w) from small a join small b on a.id = b.id
%%
select min(a.id), max(b.id) from big a join big b on a.id = b.id
%%
select a.v, count(distinct a.w) from small a join small b on a.id = b.id group by a.v
%%
select count(distinct a.v) from small a left join keyed k on k.id = a.id
%%
select a.id from small a left join (select count(*) as n from small group by ()) b on b.n = a.v
%%
select a.id from small a left join (select count(*) as n from small group by grouping sets ((), ())) b on b.n = a.v
%%
select t2.d, max(t2.c), min(t1.b) from nested t1 left join keyed t2 on t1.c = t2.a where t2.a = 7 and t1.c <> 72 group by t2.d
