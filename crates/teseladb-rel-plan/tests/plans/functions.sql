select * from unnest(array['a', 'b']) str, lateral pg_input_error_info(str, 'jsonpath')
%%
select * from unnest(array['a', 'b']) str left join lateral pg_input_error_info(str, 'jsonpath') on true
%%
select s.id, g from small s, lateral generate_series(1, s.v) g where s.id < 5
%%
select s.id, g.n, g.o from small s, lateral unnest(array[s.id, s.v]) with ordinality g(n, o)
%%
select s.id, g.* from small s, lateral rows from (generate_series(1, s.v), generate_series(1, s.id)) g(a, b)
%%
select * from generate_series(1, 5) a, lateral generate_series(a, 10) b where b > 3
%%
select * from tiny t, lateral jsonb_each(jsonb_build_object('a', t.x)) j
%%
select * from tiny t left join lateral (select g + t.y as s from generate_series(1, t.x) g) q on q.s = t.x
%%
select * from xmltable('/a/b' passing (null::xml) columns x int path '.')
%%
select t.x, j.* from tiny t, xmltable('/a/b' passing (t.x::text::xml) columns n for ordinality, v int path '.' default t.y not null) j
%%
select * from json_table(jsonb '[{"a": 1}, {"a": 2}]', '$[*]' columns (id for ordinality, a int path '$.a'))
%%
select t.x, j.* from tiny t, json_table(jsonb_build_array(t.x, t.y), '$[*]' columns (a int path '$', nested path '$.b[*]' columns (c text path '$'))) j where j.a > 2
%%
select t.x, j.a from tiny t left join json_table(jsonb_build_array(t.x), '$[*]' columns (a int path '$')) j on j.a = t.y
%%
select count(*) from json_table(jsonb '[1, 2, 3]', '$[*]' columns (a int path '$')) j group by a
%%
select u.prop, t.x from tiny t, unnest(array['asc', 'desc']::text[]) with ordinality as u(prop, ord) where t.x = 1 order by ord
%%
select u.prop, length(u.prop) from unnest(array['asc', 'desc']::text[]) with ordinality as u(prop, ord) order by ord
%%
select t.x, u.prop, pg_index_column_has_property('keyed_part'::regclass, u.col, u.prop) from tiny t, (values (1, 'asc'), (2, 'desc')) u(col, prop) order by t.x
%%
select u.prop, col from unnest(array['asc', 'desc']::text[]) with ordinality as u(prop, ord), generate_series(1, 4) col order by col, ord
%%
select g.i, t.x from generate_series(1, 5) i, lateral (select i + 1) g(i), tiny t where t.x = g.i
%%
select s.id, pg_input_error_info(str, 'int4') from small s, unnest(array['a', 'b']) str where s.id = 2
%%
select count(*), count(reads) from pg_stat_get_io()
%%
select count(*) from pg_stat_get_io()
%%
select count(*), count(b) from (select a, b from generate_series(1, 3) a, lateral (select a + 1 b) q) r
%%
select * from json_table(jsonb '[1, 2]', '$[*]' columns (a int path '$' default 1 + 1 on empty)) t
%%
select * from tiny t, lateral json_table(to_jsonb(t.x + 0), '$[*]' columns (a int path '$' default 2 * 3 on error)) j
