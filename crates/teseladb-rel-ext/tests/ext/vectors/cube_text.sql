-- Texts, good and bad, and what the reference reads in them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -P null=- -d <a database of the reference> -f cube_text.sql > cube_text.tsv
create extension if not exists cube;
create function pg_temp.reads(t text) returns text language plpgsql as $$ declare d text; begin return t::cube::text;
  exception when others then get stacked diagnostics d = pg_exception_detail; return concat_ws(' | ', sqlstate, sqlerrm, nullif(d, '')); end $$;
select t, pg_temp.reads(t) from (values (''), (' '), ('1'), ('-1'), ('+1'), ('1.'), ('.5'), ('.'), ('1.5.2'), ('1e5'), ('1e'), ('1e+'), ('1E-7'), ('1e700'), ('1e-700'),
  ('inf'), ('-Infinity'), ('+iNf'), ('infin'), ('NaN'), ('-nan'), ('nan5'), ('1,2'), ('1 , 2'), ('1,'), (',1'), ('1 2'), ('()'), ('(),()'), ('[(),()]'), ('[()]'), ('(1)'), ('(1'), ('1)'),
  ('(1,2),(3,4)'), ('[(1,2),(3,4)]'), ('[(1,2),(3,4)'), ('[1,2]'), ('[(1),2]'), ('((1),(2))'), ('(1),(1)'), ('(1),2'), ('1,(2)'), ('(1,2),(3)'), ('[(1,2),( 3 )]x'), ('(1),(2),(3)'), ('(1),'),
  ('(1)x'), ('(1e700)x'), ('(1e700),(1,2)'), ('(nan),(nan)'), ('(0),(-0)'), ('(1,2),(1,2'), ('abc'), ('1;2'), ('0x10'), ('--1'), ('(1,2)(3,4)'), ('[(1),(2)]]'), ('1a'),
  ('(' || repeat('0,', 99) || '0)'), ('(' || repeat('0,', 100) || '0)x'), (repeat('0,', 100) || '0 1'), ('(' || repeat('0,', 100) || '0),(1)'), ('(1' || repeat(',0', 100) || '),(1' || repeat(',0', 100) || ')')) v(t);
