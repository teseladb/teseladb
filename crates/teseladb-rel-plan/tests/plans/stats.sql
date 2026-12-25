select * from dep where a = 1 and b = '1'
%%
select * from dep where a = 1 and b = '1' and c = 1
%%
select * from dep where a in (1, 51) and b = '1'
%%
select * from dep where a in (1, 51) and b in ('1', '2')
%%
select * from dep where a in (1, 2, 51, 52) and b in ('1', '2')
%%
select * from dep where a in (1, 2, 51, 52) and b = '1'
%%
select * from dep where a in (1, 26, 51, 76) and b in ('1', '26') and c = 1
%%
select * from dep where a in (1, 26, 51, 76) and b in ('1', '26') and c in (1)
%%
select * from dep where a in (1, 2, 26, 27, 51, 52, 76, 77) and b in ('1', '2', '26', '27') and c in (1, 2)
%%
select * from dep where (a = 1 or a = 51) and b = '1'
%%
select * from dep where (a = 1 or a = 51) and (b = '1' or b = '2')
%%
select * from dep where (a = 1 or a = 2 or a = 51 or a = 52) and (b = '1' or b = '2')
%%
select * from dep where (a = 1 or b = '1') and b = '1'
%%
select * from dep where a = any (array[1, 51]) and b = '1'
%%
select * from dep where a = any (array[1, 51]) and b = any (array['1', '2'])
%%
select * from dep where a = any (array[1, 2, 51, 52]) and b = any (array['1', '2'])
%%
select * from dep where a = any (array[1, 26, 51, 76]) and b = any (array['1', '26']) and c = 1
%%
select * from dep where a = any (array[1, 26, 51, 76]) and b = any (array['1', '26']) and c = any (array[1])
%%
select * from dep where a = any (array[1, 2, 26, 27, 51, 52, 76, 77]) and b = any (array['1', '2', '26', '27']) and c = any (array[1, 2])
%%
select * from dep where a < any (array[1, 51]) and b > '1'
%%
select * from dep where a >= any (array[1, 51]) and b <= any (array['1', '2'])
%%
select * from dep where a <= any (array[1, 2, 51, 52]) and b >= any (array['1', '2'])
%%
select * from dep where a in (1, 51) and b = all (array['1'])
%%
select * from dep where a in (1, 51) and b = all (array['1', '2'])
%%
select * from dep where a in (1, 2, 51, 52) and b = all (array['1', '2'])
%%
select * from dep_exprs where (a * 2) = 2 and upper(b) = '1'
%%
select * from dep_exprs where (a * 2) = 2 and upper(b) = '1' and (c + 1) = 2
%%
select * from dep_exprs where (a * 2) in (2, 102) and upper(b) = '1'
%%
select * from dep_exprs where (a * 2) in (2, 102) and upper(b) in ('1', '2')
%%
select * from dep_exprs where (a * 2) in (2, 4, 102, 104) and upper(b) in ('1', '2')
%%
select * from dep_exprs where (a * 2) in (2, 4, 102, 104) and upper(b) = '1'
%%
select * from dep_exprs where (a * 2) in (2, 52, 102, 152) and upper(b) in ('1', '26') and (c + 1) = 2
%%
select * from dep_exprs where (a * 2) in (2, 52, 102, 152) and upper(b) in ('1', '26') and (c + 1) in (2)
%%
select * from dep_exprs where (a * 2) in (2, 4, 52, 54, 102, 104, 152, 154) and upper(b) in ('1', '2', '26', '27') and (c + 1) in (2, 3)
%%
select * from dep_exprs where ((a * 2) = 2 or (a * 2) = 102) and upper(b) = '1'
%%
select * from dep_exprs where ((a * 2) = 2 or (a * 2) = 102) and (upper(b) = '1' or upper(b) = '2')
%%
select * from dep_exprs where ((a * 2) = 2 or (a * 2) = 4 or (a * 2) = 102 or (a * 2) = 104) and (upper(b) = '1' or upper(b) = '2')
%%
select * from dep_exprs where ((a * 2) = 2 or upper(b) = '1') and upper(b) = '1'
%%
select * from dep_exprs where (a * 2) = any (array[2, 102]) and upper(b) = '1'
%%
select * from dep_exprs where (a * 2) = any (array[2, 102]) and upper(b) = any (array['1', '2'])
%%
select * from dep_exprs where (a * 2) = any (array[2, 4, 102, 104]) and upper(b) = any (array['1', '2'])
%%
select * from dep_exprs where (a * 2) = any (array[2, 52, 102, 152]) and upper(b) = any (array['1', '26']) and (c + 1) = 2
%%
select * from dep_exprs where (a * 2) = any (array[2, 52, 102, 152]) and upper(b) = any (array['1', '26']) and (c + 1) = any (array[2])
%%
select * from dep_exprs where (a * 2) = any (array[2, 4, 52, 54, 102, 104, 152, 154]) and upper(b) = any (array['1', '2', '26', '27']) and (c + 1) = any (array[2, 3])
%%
select * from dep_exprs where (a * 2) < any (array[2, 102]) and upper(b) > '1'
%%
select * from dep_exprs where (a * 2) >= any (array[2, 102]) and upper(b) <= any (array['1', '2'])
%%
select * from dep_exprs where (a * 2) <= any (array[2, 4, 102, 104]) and upper(b) >= any (array['1', '2'])
%%
select * from dep_exprs where (a * 2) in (2, 102) and upper(b) = all (array['1'])
%%
select * from dep_exprs where (a * 2) in (2, 102) and upper(b) = all (array['1', '2'])
%%
select * from dep_exprs where (a * 2) in (2, 4, 102, 104) and upper(b) = all (array['1', '2'])
%%
select * from dep_multi where a = 0 and b = 0
%%
select * from dep_multi where 0 = a and 0 = b
%%
select * from dep_multi where c = 0 and d = 0
%%
select * from dep_multi where a = 0 and b = 0 and c = 0 and d = 0
%%
select * from dep_multi where 0 = a and b = 0 and 0 = c and d = 0
%%
select * from mcv where a = 1 and b = '1'
%%
select * from mcv where 1 = a and '1' = b
%%
select * from mcv where a < 1 and b < '1'
%%
select * from mcv where 1 > a and '1' > b
%%
select * from mcv where a <= 0 and b <= '0'
%%
select * from mcv where 0 >= a and '0' >= b
%%
select * from mcv where a = 1 and b = '1' and c = 1
%%
select * from mcv where a < 5 and b < '1' and c < 5
%%
select * from mcv where a < 5 and '1' > b and 5 > c
%%
select * from mcv where a <= 4 and b <= '0' and c <= 4
%%
select * from mcv where 4 >= a and '0' >= b and 4 >= c
%%
select * from mcv where a = 1 or b = '1' or c = 1
%%
select * from mcv where a = 1 or b = '1' or c = 1 or d is not null
%%
select * from mcv where a in (1, 2, 51, 52) and b in ( '1', '2')
%%
select * from mcv where a in (1, 2, 51, 52, null) and b in ( '1', '2', null)
%%
select * from mcv where a = any (array[1, 2, 51, 52]) and b = any (array['1', '2'])
%%
select * from mcv where a = any (array[null, 1, 2, 51, 52]) and b = any (array['1', '2', null])
%%
select * from mcv where a <= any (array[1, 2, 3]) and b in ('1', '2', '3')
%%
select * from mcv where a <= any (array[1, null, 2, 3]) and b in ('1', '2', null, '3')
%%
select * from mcv where a < all (array[4, 5]) and c > any (array[1, 2, 3])
%%
select * from mcv where a < all (array[4, 5]) and c > any (array[1, 2, 3, null])
%%
select * from mcv where a < all (array[4, 5]) and b in ('1', '2', '3') and c > any (array[1, 2, 3])
%%
select * from mcv where a < all (array[4, 5]) and b in ('1', '2', null, '3') and c > any (array[1, 2, null, 3])
%%
select * from mcv where a = any (array[4,5]) and 4 = any(ia)
%%
select * from mcv_exprs where mod(a,20) = 1 and mod(b::int,10) = 1
%%
select * from mcv_exprs where 1 = mod(a,20) and 1 = mod(b::int,10)
%%
select * from mcv_exprs where mod(a,20) < 1 and mod(b::int,10) < 1
%%
select * from mcv_exprs where 1 > mod(a,20) and 1 > mod(b::int,10)
%%
select * from mcv_exprs where mod(a,20) = 1 and mod(b::int,10) = 1 and mod(c,5) = 1
%%
select * from mcv_exprs where mod(a,20) = 1 or mod(b::int,10) = 1 or mod(c,25) = 1 or d is not null
%%
select * from mcv_exprs where mod(a,20) in (1, 2, 51, 52, null) and mod(b::int,10) in ( 1, 2, null)
%%
select * from mcv_exprs where mod(a,20) = any (array[1, 2, 51, 52]) and mod(b::int,10) = any (array[1, 2])
%%
select * from mcv_exprs where mod(a,20) <= any (array[1, null, 2, 3]) and mod(b::int,10) in (1, 2, null, 3)
%%
select * from mcv_exprs where mod(a,20) < all (array[4, 5]) and mod(b::int,10) in (1, 2, 3) and mod(c,5) > any (array[1, 2, 3])
%%
select * from mcv_exprs where mod(a,20) = 1 or mod(b::int,10) = 1 or mod(c,5) = 1 or d is not null
%%
select * from mcv_nulls where a is null and b is null
%%
select * from mcv_nulls where a is null and b is null and c is null
%%
select * from mcv_nulls where a is null and b is not null
%%
select * from mcv_nulls where a is not null and b is null and c is not null
%%
select * from mcv_nulls where a in (0, 1) and b in ('0', '1')
%%
select * from mcv_bool where a and b and c
%%
select * from mcv_bool where not a and b and c
%%
select * from mcv_bool where not a and not b and c
%%
select * from mcv_bool where not a and b and not c
%%
select * from mcv_partial where a = 0 and b = 0 and c = 0
%%
select * from mcv_partial where a = 0 or b = 0 or c = 0
%%
select * from mcv_partial where a = 10 and b = 10 and c = 10
%%
select * from mcv_partial where a = 10 or b = 10 or c = 10
%%
select * from mcv_partial where a = 0 and b = 0 and c = 10
%%
select * from mcv_partial where a = 0 or b = 0 or c = 10
%%
select * from mcv_partial where (a = 0 and b = 0 and c = 0) or (a = 1 and b = 1 and c = 1) or (a = 2 and b = 2 and c = 2)
%%
select * from mcv_partial where (a = 0 and b = 0) or (a = 0 and c = 0) or (b = 0 and c = 0)
%%
select * from mcv_multi where a = 0 and b = 0
%%
select * from mcv_multi where c = 0 and d = 0
%%
select * from mcv_multi where b = 0 and c = 0
%%
select * from mcv_multi where b = 0 or c = 0
%%
select * from mcv_multi where a = 0 and b = 0 and c = 0 and d = 0
%%
select * from mcv_multi where (a = 0 and b = 0) or (c = 0 and d = 0)
%%
select * from mcv_multi where a = 0 or b = 0 or c = 0 or d = 0
%%
select * from expr_stats where a = 0 and (2*a) = 0 and (3*b) = 0
%%
select * from expr_stats where a = 3 and b = 3 and (a-b) = 0
%%
select * from expr_stats where a = 0 and b = 1 and (a-b) = 0
%%
select * from generated_stats where c = 0 and (3*b) = 0
%%
select * from generated_stats where d = 0 and (d-2*a) = 0
%%
select * from generated_stats where c = 0
%%
select count(*) from groups group by a, b
%%
select count(*) from groups group by a, b, c
%%
select count(*) from groups group by a, b, c, d
%%
select count(*) from groups group by b, c, d
%%
select count(*) from groups group by a, b, d
%%
select count(*) from groups group by a, (a * 5)
%%
select count(*) from groups group by (a * 5), (b + 1)
%%
select count(*) from groups group by (a * 5), (b + 1), c, d
%%
select count(*) from groups group by a, (b + 1), (c * 10)
%%
select count(*) from groups group by a, (b + 1), (c * 10), d
%%
select count(*) from groups group by a, b, e
%%
select count(*) from groups where c = 2 group by a, b
%%
select distinct a, b from groups
%%
select count(*) from groups_all group by a, b, c
%%
select count(*) from groups_all group by b, c
%%
select count(*) from groups_all group by a, (b + 1), c
%%
select count(*) from groups_all group by ctid, a, b
%%
select a, b from parent group by a, b
%%
select a, b from only parent group by a, b
%%
select * from parent where a = 0 and b = 0
%%
select * from only parent where a = 0 and b = 0
%%
select a, b from child group by a, b
%%
select a, b from parted group by a, b
%%
select a + 1, b from parted group by a + 1, b
%%
select * from parted where a = 1 and b = 1
%%
select * from split_or t1, split_or t2 where t1.a = t2.b or t1.a = 2
%%
select * from split_or where a = 1 and (b = 1 or b = 2) and c = 2
%%
select * from split_or where (a = 1 and b = 1) or (b = 2 and c = 2)
%%
select * from split_partial where (a = 1 or a = 2) and b = 2
%%
select * from dep x join groups g on x.a = g.a and x.c = g.b
%%
select * from groups_all x join groups g on x.a = g.a and x.b = g.b
%%
select * from groups_all x join groups g on x.a = g.a and x.b = g.b and x.c = g.c and x.c = g.d
%%
select * from mcv_bool b left join groups g on g.a = 1 where g.a = 1 and g.b = 2
%%
select * from mcv x join dep y on x.a = y.a where x.a = 1 and x.b = '1' and y.a = 1 and y.b = '1'
%%
select * from mcv where not (a = 1 and b = '1')
%%
select * from mcv where not (a = 1 or b = '1') and c = 3
%%
select * from mcv where a = 1 and b = '1' and c > 0 and c < 5 and d = 'x'
%%
select * from mcv where (a = 1 and b = '1') or (a = 2 and b = '2')
%%
select * from mcv where (a, b) = (1, '1')
%%
select * from mcv where a = random() * 100 and b = '1'
%%
select * from mcv where a = 1 and b like '1%'
%%
select * from mcv where a = b::int and b = '1'
%%
select * from dep where a = 1 and b = '1' and c = 1 and d = 1
%%
select * from dep where a = 1 and d = 1
%%
select * from dep where a = 1 and b = '1' and c < 5
%%
set role = plain034;
select a from hidden where a = 1 and b = '1'
%%
set role = plain034;
select a from hidden where a = 1 and b <= '1'
%%
set role = plain034;
select count(*) from hidden where a = 1 and a < 3
%%
select * from flags where a
%%
set enable_seqscan = off;
select * from flags where not a
%%
select * from flags where a is true order by n
%%
set enable_seqscan = off;
select * from flags where a is false
%%
select a from flags where a order by a
%%
set enable_seqscan = off;
select * from few_boxes where b && '(2,2),(3,3)'
%%
set enable_seqscan = off;
select * from filled_boxes where b && '(2,2),(3,3)'
