-- The types without values, by their input and output functions.
insert into vectors.pool select 'cstring', unnest(array['', 'a', '1']);
insert into vectors.chosen
select oid, 1 from pg_proc p where prosrc ~ '_(in|out)$' and prosrc <> 'internal_in' and pronargs = 1 and proargtypes[0] = 'cstring'::regtype
  and prosrc in (select prosrc from pg_proc join pg_type on typinput = pg_proc.oid where typtype = 'p');
select vectors.draw();
