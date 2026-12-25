-- Tables whose statistics are of the kinds that seldom are: one value, nulls alone, arrays, ranges, expressions and values
-- without an end, in a database of their own.
create domain checked as text collate "C" not null;
create domain short as varchar(5) collate "C" check (value <> 'none');
create type colour as enum ('red', 'green', 'blue');
create table odd (
    id int not null, same int, two int, empty int, few int, part int, skew int, arr int[], words text[] collate "C",
    none int[], r int4range, dr daterange, nr numrange, er int4range, at timestamptz, day date, long interval,
    hour time, zone timetz, num numeric, f float8, small float4, raw bytea, t text collate "C", nm name, bp char(8) collate "C",
    b bool, u uuid, net inet, mac macaddr, o oid, c "char", j jsonb, col colour, money money, bits varbit
) with (autovacuum_enabled = off);
insert into odd select i, 7, i % 2, null, case when i % 100 = 0 then i % 3 end, case when i % 3 = 0 then i end,
    case when i % 4 = 0 then i else 1 + i % 3 end,
    case when i % 10 = 0 then null when i % 10 = 1 then '{}' else array[i % 7, i % 50, i] end,
    array['w' || i % 5, 'w' || i % 200], '{}', int4range(5, 10),
    case when i % 5 = 0 then daterange(null, date '2020-01-01' + i) else daterange(date '2020-01-01' + i, date '2020-02-01' + i) end,
    case when i % 7 = 0 then 'empty' else numrange(i, i * 1.5) end, 'empty',
    case when i % 500 = 0 then 'infinity' else timestamptz '2020-01-01 00:00+00' + i * interval '1 hour' end,
    case when i % 500 = 1 then '-infinity' else date '2020-01-01' + i % 700 end, i * interval '1 minute',
    time '00:00' + i * interval '20 seconds', ((time '00:00' + i * interval '20 seconds')::text || '+02')::timetz, i / 8.0,
    case when i % 900 = 0 then 'NaN' when i % 900 = 1 then 'infinity' else sqrt(i) end, i / 3.0,
    decode(lpad(to_hex(i * 11), 8, '0'), 'hex'), 'pre' || lpad(to_hex(i * 13), 5, '0'), 'n' || i % 1000, 'b' || i % 900,
    case when i % 9 = 0 then null else i % 9 < 2 end, lpad(to_hex(i * 977), 32, '0')::uuid, inet '10.0.0.0' + i * 3,
    ('08:00:2b:' || lpad(to_hex(i / 256), 2, '0') || ':' || lpad(to_hex(i % 256), 2, '0') || ':00')::macaddr, i * 5,
    chr(65 + i % 26)::"char", jsonb_build_object('k', i % 60), (array['red', 'green', 'blue'])[1 + i % 2]::colour,
    (i / 4.0)::numeric::money, (i % 300)::bit(10)::varbit
  from generate_series(1, 4000) i;
create index odd_mod on odd ((id % 10));
create index odd_lower on odd (lower(t));
create index odd_sum on odd ((same + two), id);
create index odd_at on odd (at);
create index odd_f on odd (f);
create index odd_arr on odd using gin (arr) with (fastupdate = off);
create index odd_r on odd using gist (dr);
create index odd_part on odd (part) where part is not null;
create index odd_skew on odd (skew);
create index odd_hash on odd using hash (skew);
create index odd_brin on odd using brin (id) with (pages_per_range = 8);
create table one (x int, y text collate "C", z int4range) with (autovacuum_enabled = off);
insert into one values (3, 'only', int4range(1, 5));
create table hollow (x int, y text collate "C") with (autovacuum_enabled = off);
create table unseen (x int, y text collate "C", arr int[]) with (autovacuum_enabled = off);
insert into unseen select i, 'u' || i, array[i] from generate_series(1, 700) i;
create table other (id int not null, same int, part int, t text collate "C", f float8, arr int[], skew int, d int8)
    with (autovacuum_enabled = off);
insert into other select i, 7, case when i % 2 = 0 then i end, 'pre' || lpad(to_hex(i * 26), 5, '0'), sqrt(i * 2),
    array[i % 9], case when i % 3 = 0 then i % 5 else i end, i * 2 from generate_series(1, 1500) i;
create table lost (id int, gone int, label checked, kept text collate "C", tag short, twice int generated always as (id * 2) stored,
    other checked default 'given');
alter table lost drop column gone;
create table lost_too (id int, label text collate "C");
create table rare (k int, v int, m money[], mac macaddr8, code "char", wide text collate "C")
    with (autovacuum_enabled = off);
alter table rare alter column code set statistics 1, alter column wide set storage plain;
insert into rare select i, i % 150, array[(i % 100)::numeric::money],
    (lpad(to_hex(i % 256), 2, '0') || ':' || lpad(to_hex(i / 256), 2, '0') || ':01:02:03:04:05:06')::macaddr8,
    case when i % 50 = 0 then '' else chr(65 + i % 26) end::"char",
    (select string_agg(md5((i * 40 + j)::text), '') from generate_series(1, 35) j)
  from generate_series(1, 1200) i;
create index rare_expr on rare ((v + 1), wide);
create table rare_too (k int not null, m money[], w int) with (autovacuum_enabled = off);
insert into rare_too select i, array[(i % 120)::numeric::money], i % 7 from generate_series(1, 1800) i;
create table dark (flag bool, x int) with (autovacuum_enabled = off);
insert into dark select i % 2 = 0, i from generate_series(1, 9000) i;
create index dark_skip on dark (flag, x);
create unique index other_id on other (id);
create unique index rare_too_k on rare_too (k);
vacuum analyze one, hollow, other, rare, rare_too;
analyze odd;
vacuum (index_cleanup off) odd;
