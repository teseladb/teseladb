select * from many a join many b on a.unique1 = b.unique1 where plain_eq(a.unique2, 42)
%%
select * from many a join many b on a.unique1 = b.unique1 where my_eq(a.unique2, 42)
%%
select * from many a, texts, many b where my_eq(a.unique1, b.unique2)
%%
select my_eq(unique1, 5), max(unique2) from many group by 1
%%
select * from many a join my_series(1, 1000) g on a.unique1 = g
%%
select * from many a join my_series(1, 10) g on a.unique1 = g
%%
select my_series(1, 20) from texts
%%
select * from many a join their_series(1, 10) g on a.unique1 = g
%%
select * from many where my_like(body, 'text 12%')
%%
select * from many where my_like(body, '%12%')
%%
select * from (select unique1, my_number() over (order by unique1) n from many) x where n <= 3
%%
select unique1, my_number() over (order by unique1), row_number() over (order by unique1) from many
%%
select * from from_table('f1', 'texts', null)
%%
select * from from_table('f1', 'texts', 'doh!')
%%
select * from from_table('f1', 'texts', 'doh!') with ordinality
