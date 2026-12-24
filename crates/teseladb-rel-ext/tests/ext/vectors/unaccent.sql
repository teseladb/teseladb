set client_min_messages = error;
create extension if not exists unaccent;
create temp table word (id serial, w text);
insert into word (w) values ('foobar'), ('ёлка'), ('ЁЖИК'), ('˃˖˗˜'), ('À'), ('℃℉'), ('℗'), ('1½'), ('〝'), ('ℌ'), (''),
  ('El ñandú comió açaí'), ('Ærøskøbing Straße Łódź'), ('½¾⅞'), ('日本語 é 日'), ('ǆ ﬁ ﬄ');
select w || E'\t' || unaccent(w) || E'\t' || coalesce((ts_lexize('unaccent', w))[1], '-') from word order by id;
