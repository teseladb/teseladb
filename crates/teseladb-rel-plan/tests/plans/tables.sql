create table big (id int not null, a int, b int, c text collate "C", n int8 not null, f float8);
insert into big select i, i % 100, case when i % 10 = 0 then null else i % 1000 end, 'c' || i % 500, i::int8 * 3, i / 7.0
  from generate_series(1, 10000) i;
create unique index big_id on big (id);
create index big_a_n on big (a, n);
create index big_b on big (b);
create table mid (id int not null, big_id int, a int, t text collate "C");
insert into mid select i, i * 7, i % 50, 'text ' || i % 20 from generate_series(1, 1000) i;
create unique index mid_id on mid (id);
create index mid_big on mid (big_id);
create table small (id int not null, v int, w text collate "C" not null);
insert into small select i, i % 10, 'w' || i from generate_series(1, 100) i;
create unique index small_id on small (id);
create table tiny (x int, y int);
insert into tiny values (1, 10), (2, 20), (3, null), (null, 40), (5, 50);
create table wide (k int8 not null, p int not null, q int not null, body text collate "C");
insert into wide select i, i % 40, i / 40, repeat('x', 300) from generate_series(1, 5000) i;
create unique index wide_p_q on wide (p, q);
create table piece (id int not null, p int, q int, s int not null, t text collate "C",
  foreign key (p, q) references wide (p, q), foreign key (s) references small (id));
insert into piece select i, i % 40, case when i % 7 = 0 then null else i % 100 + 1 end, i % 100 + 1, 'p' || i
  from generate_series(1, 2000) i;
create unique index piece_id on piece (id);
create view big_view as select id, a, b, c from big where a < 50;
create table kinds (id int not null, w text collate "C", d text, h varchar(20) collate "C", net inet, r int4range,
  mr int4multirange, v tsvector, pt point, bx box, raw bytea);
insert into kinds select i, 'word' || i * 7 % 1000 || case when i % 3 = 0 then 'x' else '' end, 'Name ' || i % 150,
  case when i % 4 = 0 then null else 'h' || i end, ('10.' || i % 9 || '.' || i % 200 || '.0/24')::inet,
  case when i % 50 = 0 then 'empty' when i % 60 = 1 then int4range(i, null) else int4range(i, i + 1 + i % 37) end,
  int4multirange(int4range(i, i + 5), int4range(i + 10, i + 12 + i % 20)),
  to_tsvector('simple', 'a' || i % 5 || ' b' || i % 20 || ' c' || i % 150), point(i, i), box(point(i, i), point(i + 1, i + 1)),
  decode(lpad(to_hex(i), 6, '0'), 'hex')
  from generate_series(1, 3000) i;
create index kinds_w on kinds (w);
create index kinds_d on kinds (d text_pattern_ops);
create index kinds_raw on kinds (raw);
create table keyed (id int primary key, a int, b text collate "C" not null, c int, d int not null, unique (a, b));
insert into keyed select i, i % 100, 'b' || i, case when i % 5 = 0 then null else i % 40 end, i * 3
  from generate_series(1, 2000) i;
create unique index keyed_c on keyed (d) where c > 35;
create unique index keyed_lower on keyed (lower(b));
create index keyed_part on keyed (a) where c is null;
create index keyed_join on keyed (d, c) where a = 7;
create table booleans (x bool, y bool, z bool, w bool);
create table integers (x int, y int);
create function strictf(bool, bool) returns bool language plpgsql as $$begin return $1 and not $2; end$$ strict;
create function opaque_array(int[]) returns int[] language plpgsql as $$begin return $1; end$$ strict;
vacuum analyze;
create table measure (at int not null, who int, val int, note text) partition by range (at);
create table measure_1 partition of measure for values from (0) to (1000);
create table measure_2 partition of measure for values from (1000) to (2000);
create table measure_3 partition of measure for values from (2000) to (3000);
create table measure_d partition of measure default;
create index measure_at on measure (at);
create index measure_who on measure (who);
create table place (kind text, id int, size int) partition by list (kind);
create table place_a partition of place for values in ('a');
create table place_b partition of place for values in ('b', 'c');
create table place_n partition of place for values in (null);
create table spread (id int primary key, v int) partition by hash (id);
create table spread_0 partition of spread for values with (modulus 3, remainder 0);
create table spread_1 partition of spread for values with (modulus 3, remainder 1);
create table spread_2 partition of spread for values with (modulus 3, remainder 2);
create table grid (a int, b int, c int) partition by range (a, b);
create table grid_1 partition of grid for values from (0, 0) to (10, 0);
create table grid_2 partition of grid for values from (10, 0) to (10, 50);
create table grid_3 partition of grid for values from (10, 50) to (maxvalue, maxvalue);
create table nested (a int, b int, c int) partition by range (a);
create table nested_1 partition of nested for values from (0) to (100) partition by list (b);
create table nested_1a partition of nested_1 for values in (0, 1, 2);
create table nested_1b partition of nested_1 for values in (3, 4);
create table nested_2 (c int, gone int, b int, a int);
alter table nested_2 drop column gone;
alter table nested attach partition nested_2 for values from (100) to (200);
create table flags (f bool, v int) partition by list (f);
create table flags_t partition of flags for values in (true);
create table flags_f partition of flags for values in (false);
create table empty_parts (a int) partition by range (a);
create table elder (id int, name text);
create table younger (extra int) inherits (elder);
create table youngest (check (id > 1000)) inherits (younger);
create index elder_id on elder (id);
create index younger_id on younger (id);
insert into measure select n, n % 50, n % 7, 'note ' || n from generate_series(0, 3499) n;
insert into place select (array['a', 'b', 'c', null])[1 + n % 4], n, n % 100 from generate_series(1, 2000) n;
insert into spread select n, n % 10 from generate_series(1, 3000) n;
insert into grid select n % 20, n % 100, n from generate_series(0, 1999) n;
insert into nested select n % 200, n % 5, n from generate_series(0, 3999) n;
insert into flags select n % 3 = 0, n from generate_series(1, 900) n;
insert into elder select n, 'e' || n from generate_series(1, 500) n;
insert into younger select n, 'y' || n, n % 3 from generate_series(501, 1000) n;
insert into youngest select n, 'z' || n, n % 5 from generate_series(1001, 2000) n;
vacuum analyze measure, place, spread, grid, nested, flags, elder, younger, youngest;
create table found (id int not null, k int, t text collate "C", tags int[], doc tsvector, j jsonb, pt point, pq point,
  r int4range, at int not null, code int not null) with (autovacuum_enabled = off);
create index found_k on found using hash (k);
create index found_t on found using spgist (t);
create index found_tags on found using gin (tags) with (fastupdate = off);
create index found_doc on found using gin (doc) with (fastupdate = off);
create index found_j on found using gin (j) with (fastupdate = off);
create index found_two on found using gin (tags, doc) with (fastupdate = off) where code > 5;
create index found_pt on found using gist (pt);
create index found_pq on found using spgist (pq);
create index found_r on found using gist (r) include (id);
create index found_at on found using brin (at) with (pages_per_range = 4);
create index found_code on found using brin (code, (k + 1)) with (pages_per_range = 16);
insert into found select i, i % 700, 'k' || i % 3000, array[i % 50, i % 80 + 100, i % 1000 + 1000],
  to_tsvector('simple', 'a' || i % 40 || ' b' || i % 300 || ' c' || i % 7),
  jsonb_build_object('a', i % 90, 'b', jsonb_build_array(i % 11, i % 400)),
  point(i % 100, i / 100), point(i / 100, i % 100), int4range(i, i + 1 + i % 37), i, i * 7919 % 1000
  from generate_series(1, 20000) i;
analyze found;
-- Without a look at the indexes, whose GIN keep saying that they are empty: ours have no numbers of their own.
vacuum (index_cleanup off) found;
create table made (
    id int primary key,
    a int,
    twice int generated always as (a * 2) virtual,
    label text generated always as (coalesce('n' || (a % 7)::text, 'none')) virtual,
    kept int generated always as (a + 1) stored,
    check (twice >= 0)
);
insert into made select i, i % 200 from generate_series(1, 2000) i;
create index made_a on made (a);
create table made_parts (a int, twice int generated always as (a * 2) virtual not null, b int) partition by range (a);
create table made_parts_1 partition of made_parts for values from (0) to (100);
create table made_parts_2 partition of made_parts for values from (100) to (200);
insert into made_parts (a, b) select i % 200, i from generate_series(1, 1000) i;
vacuum (analyze) made, made_parts;
create function mid_of(int) returns setof mid language sql stable as 'select * from mid where a = $1';
create function ids_of(lo int, hi int) returns setof int language sql stable as 'select id from small where v between lo and hi';
create function counts_of(above int) returns table (a int, n bigint) language sql stable as
  'select a, count(*) from mid where id > above group by a';
create function wide_ids() returns setof int8 language sql stable as 'select id from small';
create function any_rows(int) returns setof record language sql stable as 'select id, w from small where v = $1';
create function atomic_ids(lo int) returns setof int language sql stable begin atomic; select id from small where v > lo; end;
create function whole_mid(int) returns setof mid language sql stable as 'select m from mid m where m.a = $1';
create function nested_ids(n int) returns setof int language sql stable as
  'select id from small s where exists (select 1 from tiny where x = s.v and y > n)';
create function volatile_ids() returns setof int language sql as 'select id from small';
create function strict_ids(int) returns setof int language sql stable strict as 'select id from small where v = $1';
create function one_id(int) returns int language sql stable as 'select id from small where v = $1';
create function two_steps() returns setof int language sql stable as 'select 1; select id from small';
create function mid_union(int) returns setof mid language sql stable as
  'select * from mid where a = $1 union all select * from mid where id = $1';
create role plain034;
create table guarded (id int not null, owner text collate "C", level int, note text collate "C");
insert into guarded select i, 'o' || i % 10, i % 5, 'n' || i from generate_series(1, 1000) i;
create unique index guarded_id on guarded (id);
create table guarded_too (like guarded);
insert into guarded_too select * from guarded where id <= 300;
alter table guarded enable row level security;
alter table guarded_too enable row level security;
create policy low on guarded for select using (level < 3);
create policy own on guarded_too for select using (owner = 'o1');
create policy late on guarded_too as restrictive for select using (id > 20);
grant select on guarded, guarded_too, tiny, small to plain034;
vacuum analyze guarded, guarded_too;
