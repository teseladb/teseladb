-- Paths and queries by chance and what the reference answers for them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -P null=- -d <a database of the reference> -f ltree.sql > ltree.tsv
create extension if not exists ltree;
select setseed(0.4) \g /dev/null
create temp table patterns as select row_number() over () as n, p::lquery from (values
  ('*'), ('a'), ('a.*'), ('*.b'), ('*.b.*'), ('!a'), ('!a.*'), ('*.!b'), ('a|b.*'), ('*{1}'), ('*{2,}.b'), ('*{,2}.B_x@'), ('*{1,3}'),
  ('a{,}'), ('a{,1}.*'), ('a|B{1,2}.*'), ('!a{2}.*'), ('!a|b|c{,}.*'), ('b*.*'), ('*.B*@.*'), ('*.x%.*'), ('*.x_b%.*'), ('*.B%@.*'),
  ('*.b_y%*.*'), ('*.X_B%@*'), ('A@.b.*'), ('*{0}'), ('*.a.*{1}.a.*'), ('*.a.*.b.*.c'), ('*{,}.a{1,}.*{0,1}'), ('ñ@.*'), ('*.!Ñ@.*'),
  ('*.b|x*|ñ_%@{1,2}.*{,3}'), ('a.b.*'), ('a.b.c'), ('*.a.*{007}')) v(p);
create temp table conditions as select row_number() over () as n, q::ltxtquery from (values
  ('a'), ('!a'), ('a & b'), ('a|b'), ('a & !b'), ('!(a & b)'), ('!!c'), ('(a|b)&!(c|ñ)'), ('B@'), ('x%'), ('x*'), ('b_y%*'), ('X_B%@*'),
  ('a & (b | c) & !B_x'), ('ñ@ | Ñ'), ('a|b&c|x_y'), ('a&(b&(c&d))'), ('a|(b|(c|d))'), ('( ( a ) )'), ('!A@ & !b*@')) v(q);
create temp table paths as select n, (select coalesce(string_agg(
    ('{a,a,a,b,b,b,c,A,B,b_x,B_X,x_b,x_y,b_yes,ñ,Ñ,bb,-}'::text[])[1 + floor(random() * 18 + 0 * (g.n + i))::int], '.'), '')::ltree
  from generate_series(1, g.n % 6) i) as a, floor(random() * 9)::int - 4 as x, floor(random() * 9)::int - 4 as y
  from generate_series(1, 720) g(n);
create function pg_temp.maybe(f text, p ltree, x int, y int) returns text language plpgsql as $$
  declare r text; begin execute format('select %s($1, $2, $3)', f) into r using p, x, y; return r; exception when others then return sqlerrm; end $$;
select a.a, b.a, a.x, a.y, p.p, q.q, (a.a ~ p.p)::int, (a.a @ q.q)::int, (a.a @> b.a)::int, (a.a <@ b.a)::int, sign(ltree_cmp(a.a, b.a))::int,
  a.a || b.a, nlevel(a.a), index(a.a, b.a), index(a.a, b.a, a.x), index(a.a || b.a, b.a, a.y), hash_ltree(a.a), hash_ltree_extended(a.a, a.x),
  pg_temp.maybe('subltree', a.a, a.x, a.y), pg_temp.maybe('subpath', a.a, a.x, a.y), lca(a.a, b.a), lca(array[a.a, b.a, a.a]),
  array[a.a, b.a] ?~ p.p, array[a.a, b.a] ?@ q.q, array[a.a, b.a] ?@> c.a, array[a.a, b.a] ?<@ c.a
from paths a join paths b on b.n = 1 + (a.n * 7) % 720 join paths c on c.n = 1 + (a.n * 11) % 720
  join patterns p on p.n = 1 + a.n % 36 join conditions q on q.n = 1 + (a.n / 3) % 20 order by a.n;
