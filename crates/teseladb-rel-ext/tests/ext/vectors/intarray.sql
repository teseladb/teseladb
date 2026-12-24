-- Arrays and queries by chance and what the reference answers for them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -d <a database of the reference> -f intarray.sql > intarray.tsv
create extension if not exists intarray;
select setseed(0.3) \g /dev/null
create temp table queries as select row_number() over () as n, q::query_int from (values
  ('1'), ('!1'), ('1&2'), ('1|2'), ('1|2|3|4'), ('1&2&3'), ('!(1&2)'), ('!!3'), ('(1|2)&!(3|4)'), ('1&2|3&4'), ('-1|!0'),
  ('((1))'), (' 1 & ( 2 | !3 ) '), ('!(!5|6)&7'), ('1|(2|(3|4))'), ('1&(2&(3&4))'), ('!1&!2&!3'), ('(1&2|3)&(4|5|6)')) v(q);
create temp table arrays as select n, (select coalesce(array_agg(floor(random() * 12 + 0 * (n + i))::int - 2), '{}')
  from generate_series(1, n % 9) i) as a, floor(random() * 14)::int - 7 as x, floor(random() * 14)::int - 7 as y
  from generate_series(1, 900) n;
select a.a, b.a, a.x, a.y, q.q, (a.a @@ q.q)::int, (q.q ~~ a.a)::int, (a.a @> b.a)::int, (a.a <@ b.a)::int, (a.a && b.a)::int,
  _int_same(a.a, b.a)::int, _int_different(a.a, b.a)::int, a.a | b.a, a.a & b.a, a.a - b.a, a.a + b.a, a.a + a.x, a.a - a.x, a.a | a.x,
  icount(a.a), sort(a.a), sort(a.a, 'dEsC'), sort_asc(a.a), sort_desc(a.a), uniq(a.a), idx(a.a, a.x), subarray(a.a, a.x), subarray(a.a, a.x, a.y), intset(a.x)
from arrays a join arrays b on b.n = 1 + (a.n * 7) % 900 join queries q on q.n = 1 + a.n % 18 order by a.n;
