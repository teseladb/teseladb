select x, count(*) from collated group by x having x = 'abc' collate loose
%%
select x, count(*) from collated group by x having x = 'abc' collate strict_icu
%%
select x, count(*) from collated group by x having x = 'abc' collate strict_icu and x >= 'a' collate loose
%%
select x, count(*) from collated group by x having (case x when 'abc' collate loose then true else false end)
%%
select x, count(*) from collated group by x having (case x when 'abc' collate strict_icu then true else false end)
%%
select x, count(*) from collated group by x having (case x when 'abc' then x > 'b' collate strict_icu else false end)
%%
select x, count(*) from collated group by x having (case when x = 'abc' then true else false end)
%%
select x, count(*) from collated group by x having (case upper(x) when 'ABC' then true else false end)
%%
select x, count(*) from collated group by x having upper(x) = 'ABC'
%%
select x, count(*) from collated group by x having length(x) > 2
%%
select x, count(*) from collated group by x having x in ('abc', 'abd')
%%
select x, count(*) from collated group by x having x = any (array['abc', 'abd'] collate strict_icu)
%%
select x, count(*) from collated group by x having x like 'a%'
%%
select x, n, count(*) from collated group by x, n having (x, n) > ('a', 3)
%%
select x, n, count(*) from collated group by x, n having row(n, x collate strict_icu) < row(4, 'b')
%%
select y, count(*) from collated group by y having upper(y) = 'ABC' and y > 'a' collate loose
%%
select x, count(*) from collated group by x having x is not null
%%
select * from (select distinct on (x) id, x from collated order by x, id) s where x = 'abc' collate loose
%%
select * from (select distinct on (x) id, x from collated order by x, id) s where x = 'abc' collate strict_icu
%%
select * from (select distinct x from collated) s where length(x) = 3
%%
select * from (select x, count(*) over (partition by x) from collated) s where x = 'abc'
%%
select * from (select x, count(*) over (partition by x) from collated) s where x = 'abc' collate strict_icu
%%
select * from (select x from collated union select x from collated) s where x = 'abc' collate loose
%%
select * from (select x from collated union select x from collated) s where x = 'abc' collate strict_icu
