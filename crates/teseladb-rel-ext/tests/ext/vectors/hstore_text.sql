-- Texts, good and bad, and what the reference reads in them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -P null=- -d <a database of the reference> -f hstore_text.sql > hstore_text.tsv
create extension if not exists hstore;
create function pg_temp.reads(t text) returns text language plpgsql as $$
  begin return t::hstore::text; exception when others then return sqlstate || ' ' || sqlerrm; end $$;
select t, pg_temp.reads(t) from (values
  (''), ('  '), ('a=>1'), (' a => 1 , b => 2 '), ('a=>1,'), ('a=>1,,b=>2'), ('a'), ('a='), ('a=>'), ('a=> '), ('a>1'), ('a=1'), ('a= >1'), ('=>1'),
  ('a=>1 b=>2'), ('a b=>1'), ('"a"=>"1"'), ('"a"b=>1'), ('"a=>1'), ('a=>"1'), ('"a\"b"=>"\\"'), ('a\'), ('"a\'), ('a=>b\'), ('\a=>\"'),
  ('a=>null'), ('a=>NuLL'), ('a=>"null"'), ('a=>\null'), ('null=>null'), ('a=>nulls'), ('a=>=b'), ('a=>b=c'), ('a=>b=>c'), ('a=>,b=>1'), ('a=>,'),
  (',a=>1'), ('a,b=>1'), ('a=>1,a=>2'), ('a=>1, aa=>2, b=>3, "a"=>4'), ('""=>""'), ('""=>'), ('ñ=>ñ'), ('ñ ñ=>1'), ('a=>ñ ñ'), ('a"b=>c"d'),
  ('a=>1' || chr(11) || ',' || chr(12) || 'b=>2'), ('a\=b=>1'), ('a=>1\,2'), ('a\ b=>c\ d'), ('a =>1'), ('a=>"1"2'), ('"a" "b"=>1')) v(t);
