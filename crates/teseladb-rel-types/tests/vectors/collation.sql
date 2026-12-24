-- Writes collation.tsv: psql -X -A -t -F '<tab>' -f collation.sql -o collation.tsv, against the reference 19.0.
-- Each row has a locale of the Unicode provider, two texts and how the first one compares with the second.
set client_min_messages = error;
begin;
create schema vectors;
set local search_path = vectors;
select setseed(0.29);
create temp table letter as
  select row_number() over () as n, c
  from unnest(array['a','A','á','Á','à','ä','Ä','å','æ','b','B','c','C','ç','ch','d','e','é','E','ê','h','i','I','ı','İ','l',
    'll','ł','n','N','ñ','Ñ','o','ö','ő','ø','s','ß','ss','š','t','u','ü','v','w','y','z','ž','Z','1','2','10','9',' ','-',
    '_','.',',','''','(','$','€','а','Б','ё','α','Σ','ς','中','文','あ','ア','ก','א','ا','한', U&'e\0301', U&'n\0303']) c;
create temp table word as
  select w, (select string_agg(c, '' order by k)
             from generate_series(1, 1 + (random() * 5)::int + w * 0) k
             join letter on n = 1 + ((hashint8extended(w, 29) >> (k::int * 8)) & 1023) % 78) as t
  from generate_series(1::bigint, 600) w;
create function vectors.sign(a text, b text, name text) returns text language plpgsql as $$
declare result text;
begin
  execute format('select case when $1 < $2 collate %1$I then ''-1'' when $1 > $2 collate %1$I then ''1'' else ''0'' end', name)
    into result using a, b;
  return result;
end $$;
create collation vectors.numeric_upper (provider = icu, locale = 'en-u-kn-true-kf-upper');
create collation vectors.no_case (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
create collation vectors.no_accents (provider = icu, locale = 'und-u-ks-level1-kc-true', deterministic = false);
create collation vectors.shifted (provider = icu, locale = 'und-u-ka-shifted', deterministic = false);
create collation vectors.phonebook (provider = icu, locale = 'de-u-co-phonebk');
create collation vectors.traditional (provider = icu, locale = 'es-u-co-trad');
select l.locale, a.t, b.t, vectors.sign(a.t, b.t, l.name)
from (values ('und-x-icu', 'und'), ('es-x-icu', 'es'), ('de-x-icu', 'de'), ('sv-x-icu', 'sv'), ('da-x-icu', 'da'),
        ('tr-x-icu', 'tr'), ('cs-x-icu', 'cs'), ('fr-CA-x-icu', 'fr-CA'), ('ja-x-icu', 'ja'), ('zh-x-icu', 'zh'),
        ('numeric_upper', 'en-u-kn-true-kf-upper'), ('no_case', 'und-u-ks-level2'),
        ('no_accents', 'und-u-ks-level1-kc-true'), ('shifted', 'und-u-ka-shifted'), ('phonebook', 'de-u-co-phonebk'),
        ('traditional', 'es-u-co-trad')) l(name, locale)
join word a on a.w <= 300 join word b on b.w = a.w + 300
where a.t is not null and b.t is not null
order by l.locale, a.w;
rollback;
