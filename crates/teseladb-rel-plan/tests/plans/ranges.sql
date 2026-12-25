select current_date <@ daterange 'empty'
%%
select current_date <@ daterange(NULL, NULL)
%%
select current_date <@ daterange('2000-01-01', NULL, '[)')
%%
select current_date <@ daterange(NULL, '2000-01-01', '(]')
%%
select current_date <@ daterange('-Infinity', '1997-04-10'::date, '()')
%%
select current_date <@ daterange('2002-09-25'::date, 'Infinity', '[]')
%%
select daterange('-Infinity', '1997-04-10'::date, '()') @> current_date
%%
select now() <@ tstzrange('2024-01-20 00:00', '2024-01-21 00:00')
%%
select (random() * 10)::int <@ int4range(1, 5)
%%
select clock_timestamp() <@ tstzrange('2024-01-20 00:00', NULL)
%%
select id from big where id <@ int4range(10, 20)
%%
select id from small where (select max(x) from tiny) <@ int4range(10, 20)
%%
select id from small where id + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 <@ int4range(10, 20)
