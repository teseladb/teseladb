set geqo_threshold = 2;
select b.id, m.t from big b join mid m on b.id = m.big_id where m.a = 3
%%
set geqo_threshold = 2;
select count(*) from big b, mid m, small s where b.id = m.big_id and m.a = s.id
%%
set geqo_threshold = 2;
select s.w, count(b.id) from small s left join mid m on m.a = s.id left join big b on b.id = m.big_id where s.v < 3 group by s.w order by s.w
%%
set geqo_threshold = 2;
select * from tiny a, tiny b, tiny c where a.x < b.x
%%
set geqo_threshold = 2;
select b.id from big b where b.a in (select m.a from mid m, small s where m.a = s.id and s.v = 2)
%%
set geqo_threshold = 2;
select b.id, s.w, r.v from big b full join small s on b.a = s.id join mid m on m.big_id = b.id left join small r on r.id = m.a
%%
set geqo_threshold = 4;
set geqo_seed = 0.5;
select count(*) from big b, mid m, small s, tiny t, small k where b.id = m.big_id and m.a = s.id and t.x = s.v and k.id = b.a
%%
set geqo_threshold = 4;
set geqo_pool_size = 3;
set geqo_generations = 7;
set geqo_selection_bias = 1.5;
select count(*) from big b, mid m, small s, tiny t, small k where b.id = m.big_id and m.a = s.id and t.x = s.v and k.id = b.a
%%
select count(*) from tiny t1, tiny t2, tiny t3, tiny t4, tiny t5, tiny t6, tiny t7, tiny t8, tiny t9, tiny t10, tiny t11, tiny t12 where t1.x = t2.y and t2.x = t3.y and t3.x = t4.y and t4.x = t5.y and t5.x = t6.y and t6.x = t7.y and t7.x = t8.y and t8.x = t9.y and t9.x = t10.y and t10.x = t11.y and t11.x = t12.y
%%
set geqo_seed = 0.7;
select count(*) from big b1, mid m1, small s1, tiny t1, small k1, big b2, mid m2, small s2, tiny t2, small k2, small s3, tiny t3 where b1.id = m1.big_id and m1.a = s1.id and t1.x = s1.v and k1.id = b1.a and b2.id = m2.big_id and m2.a = s2.id and t2.x = s2.v and k2.id = b2.a and b1.b = b2.id and s3.id = m2.id and t3.y = s3.v
%%
set geqo = off;
select count(*) from big b, mid m, small s where b.id = m.big_id and m.a = s.id
