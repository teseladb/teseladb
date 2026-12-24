-- Pairs of texts and what the reference answers for them, by the collation "C". How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -d <a database of the reference> -f citext.sql > citext.tsv
create extension if not exists citext;
select setseed(0.5) \g /dev/null
with p as (select string_to_array('a,A,b,B,z,Z,é,É,ñ,Ñ,ß,İ,_,0,Ж,ж', ',') as p),
words as materialized (select n, (select coalesce(string_agg(p[1 + floor(random() * 16 + 0 * (n + i))::int], '' order by i), '')
  from p, generate_series(1, n % 4) i) as w from generate_series(1, 800) n)
select a.w, b.w, citext_cmp(a.w::citext, b.w::citext collate "C"), citext_pattern_cmp(a.w::citext, b.w::citext),
  (a.w::citext = b.w::citext)::int, (a.w::citext < b.w::citext collate "C")::int,
  (a.w::citext >= b.w::citext collate "C")::int, (a.w::citext ~<=~ b.w::citext)::int,
  citext_smaller(a.w::citext, b.w::citext collate "C"), citext_larger(a.w::citext, b.w::citext collate "C")
from words a join words b on b.n = 1 + (a.n * 37) % 800 order by a.n;
