-- What the scripts of vectors share. A script fills `pool` with the values of each type and `chosen` with the functions,
-- and `draw` calls each function on the reference with values taken at random. scripts/rel-vectors.py runs them.
begin;
create schema vectors;
set local search_path = pg_catalog, vectors;
set local timezone = 'America/New_York';
set local datestyle = 'ISO, MDY';
create table vectors.pool(type regtype, value text);
-- The values of one argument, from 1, of one function, in place of those of its type.
create table vectors.special(source text, argument int, value text);
create table vectors.chosen(proc oid, times int);
create table vectors.answer(id serial, proc oid, source text, result regtype, types text, settings text, args text[], answer text);

-- The text of the result of a call, or its error after a `!`.
create function vectors.probe(proc oid, types oid[], args text[], settings text) returns text language plpgsql as $$
declare
  call text;
  result text;
  code text;
  setting text;
begin
  -- An array of texts goes as its values, because its text is of the arrays and not of the function.
  select format('select case when v is not null then format(''%%s'', %s) end from (select pg_catalog.%I(%s)) f(v)',
      case p.prorettype when 'text[]'::regtype then 'array_to_string(v, E''\x1f'', E''\x1e'')' else 'v' end, p.proname,
      (select coalesce(string_agg(format('$1[%s]::%s', i,
        case types[i] when 'bpchar'::regtype then 'bpchar' when 'bit'::regtype then '"bit"' else format_type(types[i], null) end), ', ' order by i), '')
       from generate_subscripts(types, 1) i))
    into call from pg_proc p where p.oid = proc;
  begin
    for setting in select regexp_split_to_table(settings, ';') loop
      perform set_config(split_part(setting, '=', 1), split_part(setting, '=', 2), true);
    end loop;
    execute call into result using args;
    return '=' || result;
  exception when others then
    get stacked diagnostics code = returned_sqlstate, result = message_text;
    return '!' || code || ' ' || result;
  end;
end $$;

-- The functions of these types, with one of the first list at least and all in either list.
create function vectors.choose(times int, own regtype[], others regtype[] default '{}', skip text default '^$') returns void
language sql as $$
  insert into vectors.chosen
  select min(p.oid::int)::oid, times from pg_proc p
  where p.prolang = 12 and p.prokind = 'f' and not p.proretset and p.provolatile <> 'v' and p.provariadic = 0
    and p.oid < 10000 and (p.proargtypes::oid[] || p.prorettype) && own::oid[]
    and (p.proargtypes::oid[] || p.prorettype) <@ (own || others)::oid[] and p.pronargs > 0
    and p.prosrc !~ skip and p.prosrc !~ '^gist_|_subdiff$|_support$|sortsupport|skipsupport|^gin_'
  group by p.prosrc
$$;

create function vectors.draw(settings text default null) returns void language plpgsql as $$
declare
  one record;
  args text[];
begin
  -- What an earlier draw set.
  perform set_config('extra_float_digits', '1', true), set_config('timezone', 'America/New_York', true),
    set_config('datestyle', 'ISO, MDY', true),
    set_config('bytea_output', 'hex', true);
  reset intervalstyle;
  for one in
    select p.oid, p.prosrc, p.prorettype, array(select unnest(p.proargtypes)) as types, c.times
    from vectors.chosen c join pg_proc p on p.oid = c.proc order by p.prosrc, p.oid
  loop
    for i in 1..one.times loop
      select array_agg(coalesce(
          (select value from vectors.special s where s.source = one.prosrc and s.argument = a order by random() limit 1),
          (select value from vectors.pool p where p.type = one.types[a] order by random() limit 1)) order by a)
        into args from generate_series(1, cardinality(one.types)) a;
      insert into vectors.answer(proc, source, result, types, settings, args, answer)
      values (one.oid, one.prosrc, one.prorettype, (select string_agg(t::text, ',') from unnest(one.types) t), settings, args,
              vectors.probe(one.oid, one.types, args, settings));
    end loop;
  end loop;
  delete from vectors.chosen;
  delete from vectors.special;
end $$;
select setseed(0.29);

-- Calls a function with these arguments.
create function vectors.exact(name text, variadic given text[]) returns void language sql as $$
  insert into vectors.answer(proc, source, result, types, args, answer)
  select p.oid, p.prosrc, p.prorettype, array_to_string(p.proargtypes::oid[], ','), given,
    vectors.probe(p.oid, array(select unnest(p.proargtypes)), given, null)
  from pg_proc p where p.prosrc = name order by p.oid limit 1
$$;
