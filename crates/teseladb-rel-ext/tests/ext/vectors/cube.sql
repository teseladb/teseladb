-- Boxes by chance and what the reference answers for them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -P null=- -d <a database of the reference> -f cube.sql > cube.tsv
create extension if not exists cube;
select setseed(0.7) \g /dev/null
create function pg_temp.numbers(n int) returns float8[] language sql volatile as $$
  select coalesce(array_agg((array[0, -0.0, 1, 2, 3.5, -1, -2.25, 1e300, 1e-7, 'inf', '-inf', 'nan', 4, 5, -3, 0.1]::float8[])[1 + floor(random() ^ 0.7 * 16)::int]), '{}') from generate_series(1, n) $$;
create function pg_temp.whole(n int) returns float8[] language sql volatile as $$
  select coalesce(array_agg(floor(random() * 9) - 3), '{}') from generate_series(1, n) $$;
create temp table made as select n, floor(random() * 11)::int - 5 as x, floor(random() * 5)::int - 1 as d, (array[0, 1, -1, 0.5, -2, 'nan', 10]::float8[])[1 + n % 7] as r,
  case when n % 3 = 0 then cube(pg_temp.numbers(n % 4 + 0 * n))
    when n % 5 = 0 then cube(pg_temp.numbers(n % 4), pg_temp.numbers(n % 4))
    else cube(pg_temp.whole(n % 4), pg_temp.whole(n % 4)) end as c from generate_series(1, 700) n;
select a.c, b.c, a.x, a.d, a.r, cube_dim(a.c), cube_ll_coord(a.c, a.x), cube_ur_coord(a.c, a.x),
  case when a.x <> 0 then a.c ~> a.x end, case when a.x between 1 and 2 * cube_dim(a.c) then a.c -> a.x end,
  cube_cmp(a.c, b.c), a.c @> b.c, a.c <@ b.c, a.c && b.c, cube_union(a.c, b.c), cube_inter(a.c, b.c), cube_size(a.c),
  a.c <-> b.c, a.c <#> b.c, a.c <=> b.c, cube_is_point(a.c), cube_enlarge(a.c, a.r, a.d), cube(a.c, a.r), cube(a.c, a.r, a.x),
  case when cube_dim(a.c) > 0 then cube_subset(a.c, array[cube_dim(a.c), 1, 1]) end, encode(cube_send(a.c), 'hex')
from made a join made b on b.n = 1 + (a.n * 11) % 700 order by a.n;
