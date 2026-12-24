select setseed(0.77);
-- Sizes, names in parts and what misc.c says of its arguments.
select vectors.exact('pg_size_pretty', v) from unnest(array['0', '1', '-1', '10239', '10240', '-10239', '-10240', '20470975', '20470976',
  '20961279', '20961280', '-20961280', '9223372036854775807', '-9223372036854775808', '1048575', '10485247', '10485248']) v;
select vectors.exact('pg_size_pretty', ((random() - 0.3) * 10 ^ (random() * 18))::int8::text) from generate_series(1, 200);
select vectors.exact('pg_size_pretty_numeric', v) from unnest(array['0', '0.5', '-0.5', '10239', '10239.9', '10240', '-10240', '10240.5',
  '20961279', '20961280', '1e30', '-1e30', 'NaN', 'Infinity', '-Infinity', '1000000000000000.5']) v;
select vectors.exact('pg_size_pretty_numeric', ((random() - 0.3)::numeric * 10::numeric ^ (random() * 25)::int)::text) from generate_series(1, 200);
select vectors.exact('pg_size_bytes', n || s || u) from unnest(array['1', '-1', '+1', '1.5', '.5', '1.', '123456789012345678', '1e2', '1E-1', '-.0',
  ' 1', '1e 2', '1e+', '12.34.5', '', '.', '-', 'a', '9007199254740992']) n, unnest(array['', ' ', '   ']) s,
  unnest(array['', 'B', 'bytes', 'kB', 'KB', 'MB', 'gb', 'TB', 'PB', 'EB', 'e', 'AB', 'BB', 'P', 'kB ', 'bytes  ', 'k B', 'b']) u;
select vectors.exact('parse_ident', v, s) from unnest(array['foo.boo', 'Schemax.Tabley', 'foo.boo[]', '', ' ', ' foo . bar ', '"a"."b"', '"a""b".c', '""',
  '"', '"abc', 'a."', 'a.""', '.a', 'a.', 'a..b', '1a', 'a1$_', 'ñandú.ÑU', '"SchemaX".Tabley', 'a b', 'a,b', 'X.Y.Z', '"a"b', '020', 'a.1', 'a . "B c" .D', 'foo.boo.zoo ', '_x', '$a']) v,
  unnest(array['t', 'f']) s;
