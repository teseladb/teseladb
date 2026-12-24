-- The operators of the classes of btree_gin and btree_gist: a line with the values of each type, and then one for each
-- operator and value on its right, with what it answers for each value on its left.
create extension if not exists btree_gin;
create extension if not exists btree_gist;
set timezone = 'Europe/Madrid';
set client_min_messages = error;
do $$ begin
  create type btree_mood as enum ('low', 'high');
  alter type btree_mood add value 'lowest' before 'low';
  alter type btree_mood add value 'middle' before 'high';
exception when duplicate_object then null; end $$;

-- The hour that is not in a day when the clocks go forward is left out: the order between the timestamps with a zone and those
-- without it does not hold there, and no index of the reference finds it.
create temp table given (type regtype, items text[]);
insert into given values
('int2', '{-32768,-300,-1,0,1,7,300,32767}'),
('int4', '{-2147483648,-40000,-32768,-1,0,7,32767,40000,2147483647}'),
('int8', '{-9223372036854775808,-3000000000,-2147483648,-1,0,7,32767,3000000000,9223372036854775807}'),
('float4', '{-Infinity,-3.4e38,-1.5,0,0.1,1,3.4e38,Infinity,NaN}'),
('float8', '{-Infinity,-1e300,-1.5,0,0.1,0.10000000149011612,1,1e300,Infinity,NaN}'),
('money', '{-$92233720368547758.08,-$1.00,$0.00,$0.01,$1234.56}'),
('oid', '{0,1,700,2147483648,4294967295}'),
('bool', '{f,t}'),
('timestamp', '{-infinity,4714-11-24 00:00:00 BC,1999-12-31 23:59:59.999999,2000-01-01 00:00:00,2024-10-27 01:30:00,2024-10-27 02:30:00,2024-10-27 03:00:00,2024-03-31 01:30:00,2024-03-31 03:30:00,infinity}'),
('timestamptz', '{-infinity,2000-01-01 00:00:00+01,2024-10-27 00:30:00+00,2024-10-27 01:30:00+00,2024-10-27 02:00:00+00,2024-03-31 01:30:00+00,2024-03-31 00:59:59+00,infinity}'),
('date', '{-infinity,4714-11-24 BC,1999-12-31,2000-01-01,2024-10-27,2024-10-28,5874897-12-31,infinity}'),
('time', '{00:00:00,00:00:00.000001,12:30:00,23:59:59.999999,24:00:00}'),
('timetz', '{00:00:00+15:59,00:00:00-15:59,12:30:00+00,13:30:00+01,14:00:00+02,24:00:00+00}'),
('interval', '{-infinity,-1 mon,-1 day,00:00:00,24:00:00,1 day,30 days,1 mon,1 mon 00:00:00.5,infinity}'),
('macaddr', '{00:00:00:00:00:00,08:00:2b:01:02:03,08:00:2b:01:02:04,ff:ff:ff:ff:ff:ff}'),
('macaddr8', '{00:00:00:00:00:00:00:00,08:00:2b:01:02:03:04:05,08:00:2b:01:02:03:04:06,ff:ff:ff:ff:ff:ff:ff:ff}'),
('inet', '{0.0.0.0/0,10.0.0.1/8,10.0.0.1,10.0.0.2,192.168.1.0/24,255.255.255.255,::,::1/64,2001:db8::1,2001:db8::1:1}'),
('cidr', '{0.0.0.0/0,10.0.0.0/8,10.0.0.0/16,192.168.1.0/24,2001:db8::/32,2001:db8::1/128}'),
('text', '{"",a,aa,aab,ab,b,ñandú,ñu,zz,"a "}'),
('bpchar', '{"",a,aa,aab,"ab  ",ab,b,ñandú,zz}'),
('name', '{"",a,aa,aab,ab,b,ñu,zz}'),
('"char"', '{"",a,b,z,~}'),
('bytea', E'{"\\\\x","\\\\x00","\\\\x0001","\\\\x6162","\\\\x616263","\\\\x6163","\\\\xff","\\\\xffff"}'),
('bit', '{0,1}'),
('varbit', '{"",0,1,00,0101,01010101,010101011,111111111111}'),
('numeric', '{-Infinity,-12345678901234567890.5,-1,0,0.00001,1,1.10,1e30,Infinity,NaN}'),
('uuid', '{00000000-0000-0000-0000-000000000000,00000000-0000-0001-0000-000000000000,5b35380a-7143-4912-9b55-f322699c6770,ffffffff-ffff-ffff-ffff-ffffffffffff}'),
('btree_mood', '{lowest,low,middle,high}');

-- `character` alone is of one character.
alter table given add name text;
update given set name = case type::text when 'character' then 'bpchar' else type::text end;

create temp table made (id serial, line text);
insert into made (line)
select concat_ws(E'\t', 'type', replace(replace(type::text, '"', ''), 'btree_mood', 'anyenum'), array_to_string(items, '|')) from given;

create function pg_temp.answer(operator oid, l text, r text, a text, b text) returns text language plpgsql as $$
declare op pg_operator; result text;
begin
  select * into op from pg_operator where oid = operator;
  begin
    execute format('select %s(($1::%s)%s, ($2::%s)%s)', op.oprcode::regproc, l,
      case when l in ('text', 'bpchar', 'name') then ' collate "C"' else '' end, r,
      case when r in ('text', 'bpchar', 'name') then ' collate "C"' else '' end)
      using a, b into result;
  exception when others then return '!' || sqlerrm; end;
  return result;
end $$;

insert into made (line)
select concat_ws(E'\t', m.amname, o.amopstrategy, replace(replace(l.type::text, '"', ''), 'btree_mood', 'anyenum'),
  replace(replace(r.type::text, '"', ''), 'btree_mood', 'anyenum'), p.oprcode::regproc, q.item,
  (select string_agg(case t.x when 'true' then '1' when 'false' then '0' else t.x end,
     case when o.amoppurpose = 'o' then '|' else '' end order by n)
   from (select n, pg_temp.answer(o.amopopr, l.name, r.name, i, q.item) x
         from unnest(l.items) with ordinality u(i, n)) t))
from pg_amop o join pg_am m on m.oid = o.amopmethod and m.amname in ('gin', 'gist')
join pg_opfamily f on f.oid = o.amopfamily
join pg_depend d on d.classid = 'pg_opfamily'::regclass and d.objid = f.oid and d.deptype = 'e'
join pg_extension e on e.oid = d.refobjid and e.extname in ('btree_gin', 'btree_gist')
join pg_operator p on p.oid = o.amopopr
join given l on l.type = o.amoplefttype or (o.amoplefttype = 'anyenum'::regtype and l.type = 'btree_mood'::regtype)
  or (o.amoplefttype = 'inet'::regtype and l.type = 'cidr'::regtype and f.opfname like '%cidr%')
join given r on r.type = o.amoprighttype or (o.amoprighttype = 'anyenum'::regtype and r.type = 'btree_mood'::regtype)
  or (o.amoprighttype = 'inet'::regtype and r.type = 'cidr'::regtype and f.opfname like '%cidr%')
cross join lateral unnest(r.items) with ordinality q(item, n)
where not (f.opfname like '%cidr%' and 'inet'::regtype in (l.type, r.type))
order by m.amname, l.type::text, o.amopstrategy, r.type::text, q.n;
select line from made order by id;
