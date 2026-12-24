-- Texts by chance and what the reference answers for them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -d <a database of the reference> -f pg_trgm.sql > pg_trgm.tsv
create extension if not exists pg_trgm;
select setseed(0.7) \g /dev/null
set extra_float_digits = 1;
with pieces as (select string_to_array(
  'a,b,c,ab,abc,wor,word,words,ord, , , , ,-,.,W,Wo,ñ,Ñu,é,ж,Ж,1,23,x_y,日本,語,two,twos,to,ß,İ', ',') as p),
words as materialized (select n, (select coalesce(string_agg(p[1 + floor(random() * 32 + 0 * (n + i))::int], '' order by i), '')
  from pieces, generate_series(1, n % 12) i) as w from generate_series(1, 1500) n)
select a.w, b.w, show_trgm(a.w), similarity(a.w, b.w), similarity_dist(a.w, b.w), (a.w % b.w)::int,
  word_similarity(a.w, b.w), (a.w <% b.w)::int, (a.w %> b.w)::int, a.w <<-> b.w, a.w <->> b.w,
  strict_word_similarity(a.w, b.w), (a.w <<% b.w)::int, (a.w %>> b.w)::int, a.w <<<-> b.w, a.w <->>> b.w
from words a join words b on b.n = 1 + (a.n * 7) % 1500 order by a.n;
