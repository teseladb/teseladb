-- How many rows an index gives for each regular expression, before looking at them, and how many of them match.
set client_min_messages = error;
create extension if not exists pg_trgm;
set max_parallel_workers_per_gather = 0;
set enable_seqscan = off;
create temp table line (id serial, t text);
insert into line (t)
select left(string_agg(w, sep order by j), 60) from (
  select i, j, (array['alpha','beta','gamma','delta','foo','bar','foobar','Foo','qwerty','abcdef','x1','2026','número','ÑANDÚ','zz','a'])
    [1 + (i * 7 + j * 5 + i * j) % 16] w,
    case (i + j) % 4 when 0 then ' ' when 1 then '-' when 2 then '' else '  ' end sep
  from generate_series(1, 400) i, generate_series(1, 4) j) s group by i order by i;
create index line_t on line using gin (t gin_trgm_ops);
analyze line;
create temp table asked (id serial, p text);
insert into asked (p) values ('foo'), ('foobar'), ('foo.*bar'), ('(foo|beta)-?gamma'), ('^alpha'), ('delta$'), ('\mbar\M'), ('[fb]oo'),
  ('[a-f]{3}'), ('q[wx]erty'), ('ab?cdef'), ('número'), ('ñandú'), ('NÚMERO'), ('2026|x1'), ('fo+bar'), ('.'), ('a'), (''), ('\d{4}'),
  ('foo bar'), ('foo\s+bar'), ('(?=foo)foob'), ('foob(?!x)ar'), ('(foo)\1'), ('[^a]lpha'), ('(alpha|beta|gamma)(delta|foo|bar)'),
  ('a.pha'), ('al..a'), ('zzz'), ('zz-?a'), ('gamma\W+delta'), ('\yfoo\y'), ('(?i)FOO'), ('(?c)Foo'), ('^(alpha|beta).*foo$'),
  ('[[:alpha:]]bar'), ('[[:digit:]]026'), ('\w+qwe'), ('(abc|bcd|cde)+f'), ('foo|.*'), ('beta{2}'), ('(ab|cd){1,3}ef'), ('x(1|2|3)'),
  ('[aeiou]{2}bar'), ('***=foo-'), ('f(o(o(b(a(r)?)?)?)?)?');
create function pg_temp.look(p text) returns text language plpgsql as $$
declare j json; n json;
begin
  execute format('explain (analyze, format json, timing off, buffers off) select * from line where t ~ %L', p) into j;
  n := j->0->'Plan';
  return (coalesce((n->>'Rows Removed by Index Recheck')::int, 0) + (n->>'Actual Rows')::float::int)::text || E'\t' || (n->>'Actual Rows')::float::int;
end $$;
select 'row' || E'\t' || t from line order by id;
select 'ask' || E'\t' || p || E'\t' || pg_temp.look(p) from asked order by id;
