-- Every character of each encoding, by its default conversions. An answer is the MD5 of those of a group of characters.
create function vectors.converted(given bytea, source name, target name) returns text language plpgsql as $$
declare
  code text;
  result text;
begin
  return encode(convert(given, source, target), 'hex');
exception when others then
  get stacked diagnostics code = returned_sqlstate, result = message_text;
  return '!' || code || ' ' || result;
end $$;
create function vectors.bytes(variadic given int[]) returns bytea language sql immutable as $$
  select decode(string_agg(lpad(to_hex(b), 2, '0'), '' order by n), 'hex') from unnest(given) with ordinality g(b, n)
$$;
create table vectors.character(kind text, part int, place int, given bytea);
insert into vectors.character
select 'one', 0, b, vectors.bytes(b) from generate_series(1, 255) b
union all select 'two', a, b, vectors.bytes(a, b) from generate_series(128, 255) a, generate_series(0, 255) b
union all select 'three', b, c, vectors.bytes(143, b, c) from generate_series(160, 255) b, generate_series(160, 255) c
union all select 'plane', b, c * 256 + d, vectors.bytes(142, b, c, d)
  from generate_series(160, 168) b, generate_series(160, 255) c, generate_series(160, 255) d
union all select 'four', a, b * 65536 + c * 256 + d, vectors.bytes(a, b, c, d)
  from generate_series(129, 254) a, generate_series(48, 57) b, generate_series(129, 254) c, generate_series(48, 57) d
  where (a + b + c + d) % 7 = 0
union all select 'point', p >> 12, p, convert_to(chr(p), 'UTF8') from generate_series(1, 65535) p where p >> 11 <> 27
union all select 'high', p >> 12, p, convert_to(chr(p), 'UTF8') from generate_series(65536, 196607) p
union all select 'top', p >> 16, p, convert_to(chr(p), 'UTF8') from generate_series(196608, 1114111, 97) p;
analyze vectors.character;
insert into vectors.answer(source, result, types, args, answer)
select 'character', 'text'::regtype, '17', array[source, target, kind, part::text],
  md5(string_agg(vectors.converted(given, source, target), ',' order by place))
from (select pg_encoding_to_char(conforencoding) source, pg_encoding_to_char(contoencoding) target from pg_conversion
      where oid < 16384) c
join vectors.character on case
  when source = 'UTF8' then kind = 'point' or kind = 'high' and pg_encoding_max_length(pg_char_to_encoding(target)) > 1
    or kind = 'top' and target in ('GB18030', 'LATIN1')
  when kind = 'one' then true
  when kind = 'two' then pg_encoding_max_length(pg_char_to_encoding(source)) > 1
  when kind = 'three' then source in ('EUC_JP', 'EUC_JIS_2004', 'JOHAB', 'EUC_TW', 'EUC_CN')
  when kind = 'plane' then source = 'EUC_TW'
  when kind = 'four' then source = 'GB18030'
  else false end
group by source, target, kind, part;
